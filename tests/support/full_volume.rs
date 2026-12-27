//! A file that has room for exactly so many bytes more, on macOS (koto#1403).
//!
//! Elsewhere a test stops a write with a limit on the size of a file
//! (`RLIMIT_FSIZE`). macOS counts an append against it from 0, not from the
//! file's end, so the append goes through. Here the file is put on a disk that
//! is really full: a small image, mounted for one command, with a symbolic
//! link at the file's own path. The append fails with `ENOSPC`.
//!
//! The image is APFS, as a Mac's own disk is, when the file has no room at
//! all. APFS refuses such an append whole and leaves the file as it was, its
//! modification time included. It never takes part of an append, so a file
//! with room for some bytes is put on HFS+, which takes what the file's last
//! block still holds. HFS+ can't serve for both: it moves the modification
//! time of a file whose append it refused, and koto then can't tell that
//! nothing was written.
//!
//! No special rights are needed. The image and its mount point lie in a new
//! folder of the Mac's per-user temporary folder, whatever `TMPDIR` says,
//! since macOS refuses a mount point on some other volumes. Finder doesn't
//! show it.
//!
//! A shell started beside the test detaches the image and removes the folder.
//! It waits for the end of a pipe that only the test holds, so it does that
//! also when the test fails or is killed. A detach that fails fails the test,
//! which names the mount point. Nothing here ends an `hdiutil` that hangs. If
//! the shell is killed too, the image stays: `hdiutil info` lists it under
//! `koto-full-volume-`, and `hdiutil detach <mount point>` detaches it.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// What an image is made with.
struct Format {
    /// The size of a block of a file.
    block: usize,
    /// The arguments of `hdiutil create`.
    create: &'static [&'static str],
}

const APFS: Format = Format {
    block: 4096,
    create: &["-size", "2m", "-fs", "APFS"],
};

const HFS: Format = Format {
    block: 512,
    create: &["-size", "1m", "-fs", "HFS+", "-fsargs", "-b 512"],
};

/// Mount an image on `$1/mnt`, say so, wait for stdin to end, and undo it.
/// The other arguments are [`Format::create`]. The two files made on the
/// image ask macOS not to write its own there, as a precaution.
const KEEPER: &str = r#"
trap '' HUP INT TERM PIPE
exec 2>&1
dir="$1"
shift
mnt="$dir/mnt"
hdiutil create "$@" -volname koto-full "$dir/image.dmg" &&
  mkdir "$mnt" &&
  hdiutil attach -nobrowse -noautoopen -mountpoint "$mnt" "$dir/image.dmg" &&
  mkdir "$mnt/.fseventsd" &&
  : > "$mnt/.fseventsd/no_log" &&
  : > "$mnt/.metadata_never_index" &&
  echo mounted || echo failed
cat > /dev/null
mounted() { mount | grep -qF " on $mnt ("; }
for try in 1 2 3 4 5; do
  mounted || break
  hdiutil detach "$mnt" || { sleep 1; hdiutil detach -force "$mnt"; }
done
if mounted; then exit 1; fi
rm -rf "$dir"
"#;

/// The mounted image; dropping it detaches it.
struct Volume {
    dir: PathBuf,
    keeper: Child,
}

impl Volume {
    fn mount(format: &Format) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("koto-full-volume-")
            .tempdir_in(user_temp_dir())
            .unwrap()
            .keep()
            .canonicalize()
            .unwrap();
        // In a process group of its own, so what ends the test's group
        // leaves it to clean up.
        let mut keeper = Command::new("/bin/sh")
            .args(["-c", KEEPER, "sh"])
            .arg(&dir)
            .args(format.create)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut said = String::new();
        let mut lines = BufReader::new(keeper.stdout.as_mut().unwrap());
        loop {
            let start = said.len();
            let read = lines.read_line(&mut said).unwrap();
            match &said[start..] {
                "mounted\n" => return Volume { dir, keeper },
                "failed\n" => break,
                _ if read == 0 => break,
                _ => {}
            }
        }
        drop(keeper.stdin.take());
        let _ = keeper.wait();
        panic!("no full volume could be mounted: {said}");
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join("mnt").join(name)
    }

    /// Write until nothing more fits. After one round an append still went
    /// through at times, so it is full once a round after a sync adds nothing.
    fn fill(&self) {
        let mut filler = std::fs::File::create(self.path("filler")).unwrap();
        loop {
            let mut added = 0;
            for size in [65536, 512] {
                let piece = vec![b'.'; size];
                let full = loop {
                    match filler.write(&piece) {
                        Ok(n) => added += n,
                        Err(e) => break e,
                    }
                };
                assert_eq!(full.raw_os_error(), Some(libc::ENOSPC), "{full}");
            }
            filler.sync_all().unwrap();
            if added == 0 {
                return;
            }
        }
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        drop(self.keeper.stdin.take());
        let mut said = String::new();
        if let Some(out) = self.keeper.stdout.as_mut() {
            let _ = out.read_to_string(&mut said);
        }
        if self.keeper.wait().is_ok_and(|ended| ended.success()) {
            return;
        }
        let left = format!(
            "the image at {} wasn't detached, or its folder wasn't removed; \
             if it's still mounted, run: hdiutil detach -force {0}\n{said}",
            self.dir.join("mnt").display()
        );
        if std::thread::panicking() {
            eprintln!("{left}");
        } else {
            panic!("{left}");
        }
    }
}

/// `run`, while the file at `path` has room for `room` bytes more. The file
/// holds what it held before, and afterwards also what `run` wrote to it.
/// `run` must add to the file at once more than `room` bytes, and `room` must
/// be less than a block.
///
/// While `run` runs, the first line of the file ends in spaces that bring the
/// file's end to `room` bytes before the end of a block. So the file must
/// hold a whole line, and its lines must be JSON, which spaces don't change.
/// What `run` copies from the file has the spaces too.
pub fn with_room<T>(path: &Path, room: u64, run: impl FnOnce() -> T) -> T {
    let held = std::fs::read(path).unwrap();
    let mode = std::fs::metadata(path).unwrap().permissions();
    let format = if room == 0 { APFS } else { HFS };
    assert!(
        (room as usize) < format.block,
        "room must be less than a block, not {room} bytes"
    );
    let line = held.iter().position(|b| *b == b'\n');
    let line = line.expect("the file holds no whole line");
    let spaces =
        (held.len() + room as usize).next_multiple_of(format.block) - held.len() - room as usize;
    let padded = [&held[..line], &vec![b' '; spaces], &held[line..]].concat();

    let volume = Volume::mount(&format);
    let there = volume.path("file");
    std::fs::write(&there, &padded).unwrap();
    std::fs::set_permissions(&there, mode.clone()).unwrap();
    volume.fill();
    std::fs::remove_file(path).unwrap();
    std::os::unix::fs::symlink(&there, path).unwrap();

    let result = run();

    assert!(path.is_symlink(), "the file was replaced, not written to");
    let mut now = std::fs::read(&there).unwrap();
    assert!(now.starts_with(&padded), "what the file held was changed");
    now.drain(line..line + spaces);
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, now).unwrap();
    std::fs::set_permissions(path, mode).unwrap();
    result
}

/// The Mac's temporary folder of this user, which `TMPDIR` doesn't change.
fn user_temp_dir() -> PathBuf {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: `confstr` writes at most `buf.len()` bytes to `buf`.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    assert!(len > 1 && len <= buf.len(), "no per-user temporary folder");
    buf.truncate(len - 1);
    std::ffi::OsString::from_vec(buf).into()
}
