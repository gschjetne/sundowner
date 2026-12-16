//! `--watch`: converting again when the files a PDF is made from change.
//!
//! These tests run the sundowner program, change files under it and wait
//! for the PDF to become what a run without `--watch` makes of them, which
//! is the same to the byte, as output is reproducible.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sundowner");

/// How long a test waits for sundowner to do something.
const PATIENCE: Duration = Duration::from_secs(60);

/// A sundowner that is watching, stopped when dropped (so also when a test
/// fails), and what it has printed so far.
struct Watcher {
    child: Child,
    printed: Arc<Mutex<String>>,
    reader: Option<JoinHandle<()>>,
}

impl Watcher {
    fn start(dir: &Path, args: &[&str]) -> Watcher {
        let mut child = Command::new(BIN)
            .current_dir(dir)
            .arg("--watch")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut err = child.stderr.take().unwrap();
        let printed = Arc::new(Mutex::new(String::new()));
        let to = printed.clone();
        let reader = std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = err.read(&mut buf) {
                to.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        Watcher {
            child,
            printed,
            reader: Some(reader),
        }
    }

    /// Wait until it has printed `text`.
    fn wait_for_message(&self, text: &str) {
        let start = Instant::now();
        while !self.printed.lock().unwrap().contains(text) {
            assert!(
                start.elapsed() < PATIENCE,
                "sundowner did not print {text:?}: {}",
                self.printed.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Stop it, and return what it printed.
    fn stop(mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            reader.join().unwrap();
        }
        let printed = self.printed.lock().unwrap().clone();
        printed
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An empty directory of the test's own.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sundowner-watch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The PDF sundowner makes of `input` in `dir` as things are, without
/// `--watch`.
fn expected(dir: &Path, input: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(BIN)
        .current_dir(dir)
        .args(["-q", "-o", "-"])
        .args(args)
        .arg(input)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// Write a file in one step, by writing another and renaming it, as many
/// editors do, so that sundowner cannot see it half written.
fn put(path: &Path, contents: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

/// Wait until the file `pdf` holds `want`.
fn wait_for(pdf: &Path, want: &[u8], after: &str) {
    let start = Instant::now();
    while std::fs::read(pdf).ok().as_deref() != Some(want) {
        assert!(
            start.elapsed() < PATIENCE,
            "{} was not made again after {after}",
            pdf.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn converts_again_when_files_change() {
    let dir = temp_dir("files");
    let pdf = dir.join("doc.pdf");
    // The picture is not there yet.
    std::fs::write(dir.join("doc.md"), "# One\n\n![](pic.png)\n").unwrap();
    std::fs::write(dir.join("other.md"), "# Other\n").unwrap();
    let watcher = Watcher::start(&dir, &["doc.md", "other.md"]);
    let mut last = expected(&dir, "doc.md", &[]);
    wait_for(&pdf, &last, "starting");
    wait_for(
        &dir.join("other.pdf"),
        &expected(&dir, "other.md", &[]),
        "starting",
    );

    let mut step = |after: &str, change: &dyn Fn()| {
        change();
        let want = expected(&dir, "doc.md", &[]);
        assert_ne!(want, last, "{after} should change the PDF");
        wait_for(&pdf, &want, after);
        last = want;
    };
    // Written in place, as some editors do.
    step("the document changed", &|| {
        std::fs::write(dir.join("doc.md"), "# Two\n\nMore text.\n\n![](pic.png)\n").unwrap()
    });
    step("its picture appeared", &|| {
        std::fs::copy("examples/sunset.png", dir.join("pic.png")).unwrap();
    });
    step("a .sundowner appeared", &|| {
        put(&dir.join(".sundowner"), "page-numbers = false\n")
    });
    step("the .sundowner changed", &|| {
        put(&dir.join(".sundowner"), "page-numbers = false\npaper = a5\n")
    });
    step("the document was replaced", &|| {
        put(&dir.join("doc.md"), "# Three\n\n![](pic.png)\n")
    });

    watcher.wait_for_message("sundowner: watching for changes");
    watcher.wait_for_message("image 'pic.png'");
    // other.md is made again only when the .sundowner it shares with
    // doc.md appears and changes, not when doc.md or its picture do. Each
    // round of conversions ends before the next begins, so it has printed
    // all that by now.
    let printed = watcher.stop();
    assert_eq!(
        printed.matches("sundowner: wrote other.pdf").count(),
        3,
        "{printed}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reports_errors_and_goes_on_watching() {
    let dir = temp_dir("errors");
    let pdf = dir.join("doc.pdf");
    std::fs::write(dir.join("doc.md"), "# One\n").unwrap();
    std::fs::write(dir.join(".sundowner"), "bogus = 1\n").unwrap();
    let watcher = Watcher::start(&dir, &["doc.md"]);
    watcher.wait_for_message("unknown setting 'bogus'");
    watcher.wait_for_message("watching for changes");
    assert!(!pdf.exists());
    std::fs::write(dir.join(".sundowner"), "paper = a5\n").unwrap();
    wait_for(&pdf, &expected(&dir, "doc.md", &[]), "the .sundowner was mended");
    // The document goes, and comes back.
    std::fs::remove_file(dir.join("doc.md")).unwrap();
    watcher.wait_for_message("doc.md: ");
    std::fs::write(dir.join("doc.md"), "# Two\n").unwrap();
    wait_for(&pdf, &expected(&dir, "doc.md", &[]), "the document came back");
    watcher.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The filters file is read again when it changes (the commands are POSIX
/// shell commands, so this is for Unix).
#[cfg(unix)]
#[test]
fn filters_file_is_watched() {
    let dir = temp_dir("filters");
    let pdf = dir.join("doc.pdf");
    let png = Path::new("examples/sunset.png").canonicalize().unwrap();
    let filter = format!("[diagram]\ncommand = cat '{}'\n", png.display());
    std::fs::write(dir.join("doc.md"), "# One\n\n```diagram\na -> b\n```\n").unwrap();
    std::fs::write(dir.join("filters"), "[other]\ncommand = false\n").unwrap();
    let watcher = Watcher::start(&dir, &["--filters", "filters", "doc.md"]);
    let code = expected(&dir, "doc.md", &["--filters", "filters"]);
    wait_for(&pdf, &code, "starting");
    put(&dir.join("filters"), &filter);
    let picture = expected(&dir, "doc.md", &["--filters", "filters"]);
    assert_ne!(code, picture);
    wait_for(&pdf, &picture, "the filters changed");
    // And again, if they are broken, when they are mended.
    put(&dir.join("filters"), "[diagram]\ncomand = cat\n");
    watcher.wait_for_message("filters: line 2: unknown setting 'comand'");
    put(&dir.join("filters"), "[diagram]\ncommand = false\n");
    wait_for(&pdf, &code, "the filters were mended");
    watcher.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn needs_files_to_read_and_write() {
    for (args, msg) in [
        (&["--watch"][..], "cannot watch standard input"),
        (&["--watch", "-"][..], "cannot watch standard input"),
        (
            &["--watch", "-o", "-", "doc.md"][..],
            "cannot write to standard output",
        ),
    ] {
        let out = Command::new(BIN)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(msg), "{args:?}: {err}");
    }
}
