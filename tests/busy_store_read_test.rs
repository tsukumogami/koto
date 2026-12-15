//! The owner's reads on a busy store (koto#954).
//!
//! `koto decisions open --person owner --at <anchor>` and
//! `koto decisions list <session> --kind=escalate` take no store lock: the
//! first test holds an exclusive `flock` on every file under the koto root
//! from a helper process and both still answer at once, with the question.
//!
//! What made them slow on a store with many live sessions was bucket round
//! trips made one after another. The second test puts a fixed latency on
//! every reply of the fake bucket and bounds the wall time of each read by
//! a number of round trips: a session's decision areas and their objects
//! are read at once, the position's own objects alongside the walk, each
//! question's aimed records at once, the sweep of every local session's
//! `koto/aimed` area with more listings in flight, and the aimed index's
//! completion marker with a listing rather than a GET whose 404 rust-s3
//! retried a second later.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Every regular file under `root`.
fn files_under(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// A helper process holding an exclusive `flock` on each of `files` until
/// it is dropped. It is a separate process, as another koto command would
/// be, so the locks conflict with the command's own.
struct Holder(std::process::Child);

impl Holder {
    fn hold(files: &[PathBuf], list: &Path) -> Holder {
        let names: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
        std::fs::write(list, names.join("\n")).unwrap();
        let mut child = std::process::Command::new("perl")
            .arg("-e")
            .arg(
                r#"use Fcntl qw(:flock);
                   open(my $list, "<", $ARGV[0]) or die;
                   my @held;
                   while (my $f = <$list>) {
                       chomp $f;
                       open(my $h, "<", $f) or next;
                       flock($h, LOCK_EX) or die "flock $f";
                       push @held, $h;
                   }
                   $| = 1;
                   print scalar(@held), "\n";
                   sleep 300;"#,
            )
            .arg(list)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("perl runs");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let held: usize = line
            .trim()
            .parse()
            .expect("the helper says how many it holds");
        assert!(held > 0, "the helper holds no file");
        Holder(child)
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run `args` on `home`, returning the output and its wall time.
fn timed(home: &Home, args: &[&str]) -> (Out, Duration) {
    let t = Instant::now();
    let out = home.run(args);
    (out, t.elapsed())
}

fn open_args(top: &str) -> Vec<&str> {
    vec![
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        top,
        "--format",
        "v1",
    ]
}

/// The owner's two reads answer, with the question, while another process
/// holds an exclusive lock on every file in the store: the tick and append
/// locks, the run journal, the anchors' open locks and the rest.
#[test]
fn owner_reads_answer_while_another_process_holds_every_lock_in_the_store() {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    for i in 0..6 {
        a.held(&format!("w{i}"), &top);
    }
    let question = a.raise("w3", "which-way", "person:owner");

    let mut files = Vec::new();
    files_under(&a.home.join(".koto"), &mut files);
    let _holder = Holder::hold(&files, &a.ws.join("held-files.txt"));

    let (open, took) = timed(&a, &open_args(&top));
    assert_eq!(open.code, Some(0), "{}\n{}", open.stdout, open.stderr);
    assert_eq!(identities(&open.json()), vec![question.clone()]);
    assert!(
        took < Duration::from_secs(10),
        "decisions open waited {took:?} while another process held the store's locks"
    );

    let (list, took) = timed(&a, &["decisions", "list", "w3", "--kind=escalate"]);
    assert_eq!(list.code, Some(0), "{}\n{}", list.stdout, list.stderr);
    assert!(list.stdout.contains("which-way"), "{}", list.stdout);
    assert!(
        took < Duration::from_secs(10),
        "decisions list waited {took:?} while another process held the store's locks"
    );
}

/// What the slow-bucket test and the scale probe read: an anchor `top`
/// holding three workflows and a child anchor holding one more, an owner
/// question in each part, and `unrelated` sessions under other anchors, one
/// in fifty with an owner question of its own.
struct Busy {
    s3: FakeS3,
    home: Home,
    top: String,
    questions: [String; 2],
}

fn busy_store(unrelated: usize) -> Busy {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let top = a.anchor("top", &[]);
    let kid = a.child_of("kid", &top, &a, &s3);
    for i in 0..3 {
        a.held(&format!("mine{i}"), &top);
    }
    a.held("kidwork", &kid);
    let questions = [
        a.raise("mine1", "q-top", "person:owner"),
        a.raise("kidwork", "q-kid", "person:owner"),
    ];
    let others: Vec<String> = (0..(unrelated / 20).max(1))
        .map(|i| a.anchor(&format!("other{i}"), &[]))
        .collect();
    // `held` writes the template; written once here, the workers below
    // init from it without racing on the file.
    a.held("seed", &others[0]);
    let template = a.ws.join("work.md");
    std::thread::scope(|scope| {
        for w in 0..16 {
            let (a, others, template) = (&a, &others, &template);
            scope.spawn(move || {
                for j in (w..unrelated).step_by(16) {
                    let name = format!("u{j}");
                    let anchor = others[j % others.len()].as_str();
                    let out = a.run_env(
                        &[("KOTO_ANCHOR", anchor)],
                        &["init", &name, "--template", template.to_str().unwrap()],
                    );
                    assert_eq!(out.code, Some(0), "{}", out.stderr);
                    if j % 50 == 0 {
                        a.raise(&name, "q-unrelated", "person:owner");
                    }
                }
            });
        }
    });
    Busy {
        s3,
        home: a,
        top,
        questions,
    }
}

/// The owner's two reads, best of `runs`, each checked for the right
/// answer: the open read lists both questions in the anchor's tree with
/// nothing unread, and the list shows the question.
fn read_both(busy: &Busy, runs: usize) -> (Duration, Duration) {
    let mut best = (Duration::MAX, Duration::MAX);
    for _ in 0..runs {
        let (open, took) = timed(&busy.home, &open_args(&busy.top));
        assert_eq!(open.code, Some(0), "{}\n{}", open.stdout, open.stderr);
        let read = open.json();
        let mut ids = identities(&read);
        ids.sort();
        let mut want = busy.questions.to_vec();
        want.sort();
        assert_eq!(ids, want, "{read}");
        assert!(unread(&read).is_empty(), "{read}");
        best.0 = best.0.min(took);

        let (list, took) = timed(
            &busy.home,
            &["decisions", "list", "mine1", "--kind=escalate"],
        );
        assert_eq!(list.code, Some(0), "{}\n{}", list.stdout, list.stderr);
        assert!(list.stdout.contains("q-top"), "{}", list.stdout);
        best.1 = best.1.min(took);
    }
    best
}

/// Each reply of the bucket takes `LATENCY`, so a read's wall time is
/// about its count of round trips made one after another. Before koto#954
/// the open read here took about 7 s (some 17 round trips) and the list
/// about 7.5 s (a one-second retry and some 16); the bounds allow 14 and
/// 10, and both reads now take about 11 and 7.
#[test]
fn owner_reads_on_a_slow_bucket_finish_in_a_few_round_trips() {
    const LATENCY: Duration = Duration::from_millis(400);
    let busy = busy_store(120);
    busy.s3.set_latency(LATENCY);
    let (open, list) = read_both(&busy, 2);
    let (open_bound, list_bound) = (LATENCY * 14, LATENCY * 10);
    eprintln!("decisions open {open:?}, decisions list --kind=escalate {list:?}");
    assert!(
        open <= open_bound && list <= list_bound,
        "wall time over the bound with every bucket reply taking {LATENCY:?}: \
         decisions open {open:?} (bound {open_bound:?}), \
         decisions list --kind=escalate {list:?} (bound {list_bound:?})"
    );
}

/// The same reads at a host's scale, timed and printed rather than
/// bounded: `BUSY_SESSIONS` unrelated sessions (2000 unless set), each
/// bucket reply taking `BUSY_LATENCY_MS` (250 unless set). Run it by name
/// with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement, minutes long"]
fn scale_probe_owner_reads_on_a_busy_store() {
    let var = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let sessions = var("BUSY_SESSIONS", 2000) as usize;
    let latency = Duration::from_millis(var("BUSY_LATENCY_MS", 250));
    let t = Instant::now();
    let busy = busy_store(sessions);
    eprintln!("set up {sessions} unrelated sessions in {:?}", t.elapsed());
    busy.s3.set_latency(latency);
    let cpu = || {
        // SAFETY: getrusage fills the struct it is handed.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut u) };
        let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        secs(u.ru_utime) + secs(u.ru_stime)
    };
    let open_args = open_args(&busy.top);
    let list_args = ["decisions", "list", "mine1", "--kind=escalate"];
    let timed_cpu = |label: &str, args: &[&str]| {
        busy.s3.clear_requests();
        let before = cpu();
        let (out, took) = timed(&busy.home, args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        eprintln!(
            "{label}: wall {took:?}, cpu {:.2}s, {} requests",
            cpu() - before,
            busy.s3.requests().len()
        );
        out
    };
    for round in 0..2 {
        let open = timed_cpu(&format!("round {round} decisions open"), &open_args);
        assert_eq!(identities(&open.json()).len(), 2, "{}", open.stdout);
        let list = timed_cpu(
            &format!("round {round} decisions list --kind=escalate"),
            &list_args,
        );
        assert!(list.stdout.contains("q-top"), "{}", list.stdout);
    }
    timed_cpu(
        "decisions backfill-aimed-index",
        &["decisions", "backfill-aimed-index"],
    );
    let list = timed_cpu("after backfill: decisions list --kind=escalate", &list_args);
    assert!(list.stdout.contains("q-top"), "{}", list.stdout);
}

/// The key that marks the bucket's index of aimed records complete.
const AIMED_INDEX_COMPLETE: &str = "koto-aimed/_complete";

/// Listings of some session's `koto/aimed/` area in what the bucket
/// recorded: one per session the escalate list sweeps.
fn aimed_area_listings(s3: &FakeS3) -> usize {
    s3.requests()
        .iter()
        .filter(|r| {
            r.list_prefix
                .as_deref()
                .is_some_and(|p| p.ends_with("/ctx/koto/aimed/"))
        })
        .count()
}

/// A list on a bucket whose aimed index isn't marked complete answers
/// from the sweep of every local session's aimed area and says on stderr
/// that the index is missing, naming the command that builds it; once the
/// backfill has run, the same list reads only the index and the sessions
/// it names, with the same answer and no such line.
#[test]
fn a_list_that_has_to_sweep_names_the_backfill_and_the_backfill_ends_the_sweep() {
    let busy = busy_store(40);
    assert!(busy.s3.object(AIMED_INDEX_COMPLETE).is_none());
    let list = ["decisions", "list", "mine1", "--kind=escalate"];

    busy.s3.clear_requests();
    let swept = busy.home.run(&list);
    assert_eq!(swept.code, Some(0), "{}\n{}", swept.stdout, swept.stderr);
    assert!(swept.stdout.contains("q-top"), "{}", swept.stdout);
    assert!(
        aimed_area_listings(&busy.s3) > 40,
        "the first list didn't sweep: {} aimed listings",
        aimed_area_listings(&busy.s3)
    );
    assert!(
        swept
            .stderr
            .contains("run `koto decisions backfill-aimed-index` once"),
        "{}",
        swept.stderr
    );

    let backfill = busy.home.run(&["decisions", "backfill-aimed-index"]);
    assert_eq!(
        backfill.code,
        Some(0),
        "{}\n{}",
        backfill.stdout,
        backfill.stderr
    );
    assert!(busy.s3.object(AIMED_INDEX_COMPLETE).is_some());

    busy.s3.clear_requests();
    let indexed = busy.home.run(&list);
    assert_eq!(
        indexed.code,
        Some(0),
        "{}\n{}",
        indexed.stdout,
        indexed.stderr
    );
    assert_eq!(indexed.stdout, swept.stdout);
    assert!(
        aimed_area_listings(&busy.s3) < 5,
        "the list after the backfill still swept: {} aimed listings",
        aimed_area_listings(&busy.s3)
    );
    assert!(
        !indexed.stderr.contains("backfill-aimed-index"),
        "{}",
        indexed.stderr
    );
}
