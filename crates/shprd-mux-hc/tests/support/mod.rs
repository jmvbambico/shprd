//! Spawning the fake `hc connect` and the stand-in for the Herdr window, and
//! reading what either did.
//!
//! The fake is [`tests/support/fake_hc.py`](fake_hc.py): a real child process on
//! a real pipe, speaking the bytes M7ef recorded. [`Window`] is its counterpart
//! for the window's `herdr-app` command line: a shell script that answers the
//! commands the host sends and writes down every one of them. Each fake gets its
//! own directory under the test's temporary folder, which is where its mode, its
//! spawn marker and its request log live — never a home directory, never the
//! person's own Herdr desktop.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

#[path = "live.rs"]
pub mod live;
pub mod window;

use std::path::{Path, PathBuf};

pub use window::Window;

/// One fake `hc connect`, with its own script directory.
///
/// The folder is deleted when the last handle goes, which also ends the child:
/// its stdin closes with the test.
#[derive(Debug)]
pub struct Fake {
    dir: std::sync::Arc<tempfile::TempDir>,
}

impl Clone for Fake {
    fn clone(&self) -> Self {
        Self {
            dir: std::sync::Arc::clone(&self.dir),
        }
    }
}

impl Fake {
    /// A fake whose first line of behaviour is `mode`.
    ///
    /// The mode names what [`fake_hc.py`](fake_hc.py) does: `normal`, `old`,
    /// `gen2`, `quiet`, `die-once`, `missed` or `doc`.
    pub fn new(mode: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("shprd-mux-hc-")
            .tempdir()
            .expect("a temporary folder for the fake");
        let fake = Self {
            dir: std::sync::Arc::new(dir),
        };
        std::fs::write(fake.dir.path().join("mode"), mode).expect("writes the mode");
        fake
    }

    /// The folder the fake keeps its mode, marker and log in.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The path to pass as the `hc` binary: a tiny shell script that runs the
    /// Python fake with this fake's folder in `FAKE_HC_DIR`.
    ///
    /// A shell wrapper rather than `python3` directly, because the client spawns
    /// the binary with `connect` as its only argument and a real `hc` takes it.
    pub fn binary(&self) -> String {
        let wrapper = self.dir.path().join("hc");
        let script = self.dir.path().join("fake_hc.py");
        std::fs::write(&script, include_str!("fake_hc.py")).expect("writes the fake");
        let text = format!(
            "#!/bin/sh\n[ \"$1\" = --warm ] && exit 0\nFAKE_HC_DIR='{}' exec python3 '{}' \"$@\"\n",
            self.dir.path().display(),
            script.display()
        );
        std::fs::write(&wrapper, text).expect("writes the wrapper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut permissions = std::fs::metadata(&wrapper)
                .expect("the wrapper exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&wrapper, permissions).expect("makes it executable");
        }
        warm(&wrapper);
        wrapper.to_string_lossy().into_owned()
    }

    /// Every method the fake was asked, in order.
    pub fn requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// How many children were spawned.
    pub fn spawns(&self) -> u32 {
        std::fs::read_to_string(self.path("child-marker"))
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or_default()
    }

    /// Whether the fake's last child has ended.
    ///
    /// The fake writes a line when it starts and one when it stops, so a test
    /// can tell "killed" from "still there" without reading the process table.
    pub fn children_finished(&self) -> bool {
        let events = self.events();
        events
            .last()
            .is_some_and(|last| last.starts_with("stopped"))
    }

    /// Every start and stop the fake recorded.
    pub fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("life"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Whether the fake is still running, by its spawn marker only: the fake
    /// exits when its stdin ends, so a test must not assume it lives.
    pub fn exists(&self) -> bool {
        self.dir().exists()
    }

    /// One path inside the fake's folder.
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

/// Runs a freshly written script until the kernel lets it start.
///
/// On Linux, `execve` of a file that some process still holds open for writing
/// fails with `ETXTBSY` ("text file busy"). The tests write a script and spawn
/// it at once while other test threads fork, and a forked child holds the
/// script's write descriptor until it execs. The host reads that spawn failure
/// as "no window" or "no core", so a test failed now and then. The script
/// answers `--warm` with nothing and writes no log, so waiting here changes no
/// behaviour the tests read back.
pub fn warm(script: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match std::process::Command::new(script)
            .arg("--warm")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Ok(_) => return,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!(
                "the fake script {} never started: {error}",
                script.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fake_window_answers_and_writes_down_what_it_was_asked() {
        let window = Window::new();
        let value = window.window().status().expect("the fake window answers");
        assert!(value.get("layout").is_some(), "{value}");
        let made = window
            .window()
            .call("space.new", &[("--name", "shprd")])
            .expect("space.new answers");
        assert_eq!(made["space"], "spcnew");
        assert_eq!(window.calls().len(), 2);
    }

    #[test]
    fn a_fake_has_its_own_folder_and_a_runnable_binary() {
        let fake = Fake::new("normal");
        let binary = fake.binary();
        assert!(std::path::Path::new(&binary).is_file(), "{binary}");
        assert_eq!(fake.spawns(), 0);
        assert!(fake.requests().is_empty());
        assert!(fake.exists());
    }
}
