//! Who holds a lock file: a stamp the holder writes into the file it has
//! just locked, and the reading a waiter makes of it.
//!
//! The stamp is one line, `<pid> <unix seconds> [<command>]`, where the
//! command is the subcommand words koto was run with (`koto context add`),
//! never its arguments. A waiter that gives up, or that has waited long
//! enough to say so, reads the stamp and names the holder (koto#954,
//! koto#938). The stamp is a courtesy: a holder that can't write it still
//! holds the lock, and a waiter that can't read one names the lock alone.

use std::io::{Seek, Write};
use std::path::Path;

/// What a lock's stamp says about its holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    /// How long it has held the lock, in whole seconds.
    pub held_secs: u64,
    /// The koto subcommand it was running, as `koto context add`, when the
    /// stamp names one.
    pub command: Option<String>,
}

impl Holder {
    /// ` (pid 123, koto context add, holding it for 4 seconds)`, the
    /// parenthesis a message puts after "another koto command".
    pub fn parenthesis(&self) -> String {
        match &self.command {
            Some(c) => format!(
                " (pid {}, `{c}`, holding it for {} seconds)",
                self.pid, self.held_secs
            ),
            None => format!(
                " (pid {}, holding it for {} seconds)",
                self.pid, self.held_secs
            ),
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// The subcommand words this process was run with, as `koto context add`:
/// the leading arguments that name a subcommand in koto's command tree.
/// Session names, flags and values are never among them, so the stamp
/// carries nothing the command was given. Worked out once per process.
fn command_words() -> Option<String> {
    static WORDS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    WORDS
        .get_or_init(|| {
            use clap::CommandFactory;
            let mut cmd = crate::cli::App::command();
            let mut words = Vec::new();
            for arg in std::env::args().skip(1) {
                let Some(sub) = cmd.find_subcommand(&arg).cloned() else {
                    break;
                };
                words.push(sub.get_name().to_string());
                cmd = sub;
            }
            (!words.is_empty()).then(|| format!("koto {}", words.join(" ")))
        })
        .clone()
}

/// Write this process's stamp into `file`, the lock file it holds.
pub fn stamp(file: &mut std::fs::File) -> std::io::Result<()> {
    let mut line = format!("{} {}", std::process::id(), now_secs());
    if let Some(c) = command_words() {
        line.push(' ');
        line.push_str(&c);
    }
    line.push('\n');
    file.set_len(0)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    file.write_all(line.as_bytes())
}

/// The holder the stamp in `path` names, or `None` when the file holds no
/// readable stamp.
pub fn read(path: &Path) -> Option<Holder> {
    let text = std::fs::read_to_string(path).ok()?;
    parse(&text, now_secs())
}

fn parse(text: &str, now: u64) -> Option<Holder> {
    let line = text.lines().next()?;
    let mut parts = line.splitn(3, ' ');
    let pid = parts.next()?.parse().ok()?;
    let since: u64 = parts.next()?.parse().ok()?;
    let command = parts
        .next()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    Some(Holder {
        pid,
        held_secs: now.saturating_sub(since),
        command,
    })
}

/// [`Holder::parenthesis`] for the stamp in `path`, or nothing when there
/// is none to read.
pub fn describe(path: &Path) -> String {
    read(path).map(|h| h.parenthesis()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_reads_back_with_its_command_and_age() {
        let h = parse("4242 1000 koto context add\n", 1007).unwrap();
        assert_eq!(
            h,
            Holder {
                pid: 4242,
                held_secs: 7,
                command: Some("koto context add".to_string()),
            }
        );
        assert_eq!(
            h.parenthesis(),
            " (pid 4242, `koto context add`, holding it for 7 seconds)"
        );
    }

    #[test]
    fn a_stamp_without_a_command_reads_as_the_person_limit_wrote_it() {
        let h = parse("17 50\n", 52).unwrap();
        assert_eq!(h.command, None);
        assert_eq!(h.parenthesis(), " (pid 17, holding it for 2 seconds)");
    }

    #[test]
    fn an_empty_or_garbled_file_names_no_holder() {
        assert_eq!(parse("", 1), None);
        assert_eq!(parse("not a stamp", 1), None);
    }

    #[test]
    fn a_stamp_written_into_a_file_reads_back() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("x.lock");
        std::fs::write(&path, "an older and longer stamp than this one\n").unwrap();
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        stamp(&mut file).unwrap();
        let h = read(&path).unwrap();
        assert_eq!(h.pid, std::process::id());
        assert!(h.held_secs <= 1);
    }
}
