#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use sundowner::config::{self, Config};
use sundowner::fonts::{Fonts, FONT_LICENSES};
use sundowner::Options;

const USAGE: &str = "\
sundowner - convert Markdown to PDF

USAGE:
    sundowner [OPTIONS] [INPUT]...

Each INPUT.md is written to INPUT.pdf next to it unless -o is given.
With no INPUT, or INPUT '-', Markdown is read from standard input.

OPTIONS:
    -o, --output <FILE>     Output file ('-' for standard output); single input only
    -c, --config <FILE>     Settings and fonts file (default: the nearest .sundowner
                            in the input's directory or a parent directory)
        --no-config         Ignore .sundowner files
    -p, --paper <SIZE>      a4 (default), a3, a5, letter, legal, or WIDTHxHEIGHT in mm
    -s, --font-size <PT>    Body font size in points (default 11)
    -m, --margin <MM>       Page margin in millimetres (default 20)
    -t, --title <TEXT>      Document title (default: first level-1 heading)
        --no-page-numbers   Do not number pages
        --front-matter      Show YAML front matter as a table at the start
        --no-front-matter   Leave YAML front matter out (the default, but
                            without a warning that it is left out)
        --justify           Justify paragraphs (the default; overrides justify = false)
        --no-justify        Set paragraphs ragged (flush left) instead of justified
    -l, --lang <TAG>        Language of the text, such as en or en-US (default: the
                            front matter's lang); English text is hyphenated
        --no-images         Do not load image files (images must be relative paths
                            inside the input file's directory)
        --filters <FILE>    Commands that turn code blocks into images, such as
                            Mermaid diagrams, by language (see the README)
    -w, --watch             Convert the inputs, then again whenever they or the
                            files they use (images, .sundowner and its fonts,
                            the filters file) change, until interrupted
    -q, --quiet             Do not print warnings (or, with --watch, the PDFs
                            written)
        --licenses          Show the licenses of sundowner, its bundled fonts
                            and the Unicode data it includes
    -h, --help              Show this help
    -V, --version           Show version

Text is set in the bundled Literata and code in Cousine, which cover Latin,
Greek and Cyrillic. Other fonts, including fallbacks for other scripts, are
added in a .sundowner file; see the README. Installed system fonts are
never used.
";

/// What the fonts of this build cover, shown after the usage.
#[cfg(not(feature = "silk"))]
const TIER: &str = "This is the europa build: Latin, Greek and Cyrillic.\n";
#[cfg(feature = "silk")]
const TIER: &str = "\
This is the silk build, which also bundles Frank Ruhl Libre and Noto Serif
Hebrew for Hebrew, Amiri for Arabic, Noto Serif Armenian for Armenian, Noto
Serif SC for Chinese and Japanese, and Gowun Batang for Korean.
";

const MM: f32 = 72.0 / 25.4;

enum ConfigChoice {
    Nearest,
    File(PathBuf),
    Ignore,
}

/// Command-line settings; `None` means "use the config file or default".
struct Args {
    inputs: Vec<String>,
    output: Option<String>,
    config: ConfigChoice,
    paper: Option<(f32, f32)>,
    font_size: Option<f32>,
    margin: Option<f32>,
    title: Option<String>,
    page_numbers: Option<bool>,
    front_matter: Option<bool>,
    justify: Option<bool>,
    lang: Option<String>,
    images: bool,
    /// The filters, or why the file that gives them cannot be read (when
    /// it changes, with --watch).
    filters: Result<sundowner::filter::Filters, String>,
    filters_file: Option<PathBuf>,
    watch: bool,
    quiet: bool,
}

fn licenses() -> String {
    let mut s = String::from(
        "sundowner is licensed under the MIT License.\n\n\
         The fonts bundled in this program are licensed under the SIL Open Font\n\
         License, Version 1.1. Their copyright notices and license follow.\n",
    );
    for (name, text) in FONT_LICENSES {
        s.push_str(&format!("\n==== {name} ====\n\n{text}\n"));
    }
    for (name, text) in sundowner::hyphenate::LICENSES {
        s.push_str(&format!("\n==== {name} ====\n\n{text}\n"));
    }
    s.push_str(&format!(
        "\n==== Unicode Character Database {} (line breaking, normalization and bidirectional data) ====\n\n{}",
        sundowner::linebreak_table::UNICODE_VERSION,
        include_str!("../LICENSE-UNICODE")
    ));
    s
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut a = Args {
        inputs: Vec::new(),
        output: None,
        config: ConfigChoice::Nearest,
        paper: None,
        font_size: None,
        margin: None,
        title: None,
        page_numbers: None,
        front_matter: None,
        justify: None,
        lang: None,
        images: true,
        filters: Ok(Default::default()),
        filters_file: None,
        watch: false,
        quiet: false,
    };
    let mut it = std::env::args_os().skip(1);
    let mut only_files = false;
    while let Some(raw) = it.next() {
        let arg = raw.to_string_lossy().into_owned();
        if only_files || arg == "-" || !arg.starts_with('-') {
            a.inputs.push(arg);
            continue;
        }
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = || -> Result<String, String> {
            if let Some(v) = inline_val.clone() {
                return Ok(v);
            }
            it.next()
                .map(|v| v.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{flag}: missing value"))
        };
        match flag.as_str() {
            "--" => only_files = true,
            "-h" | "--help" => {
                print!("{USAGE}\n{TIER}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!(
                    "sundowner {} ({})",
                    env!("CARGO_PKG_VERSION"),
                    sundowner::fonts::TIER
                );
                return Ok(None);
            }
            "--licenses" => {
                print!("{}", licenses());
                return Ok(None);
            }
            "-o" | "--output" => a.output = Some(value()?),
            "-c" | "--config" => a.config = ConfigChoice::File(PathBuf::from(value()?)),
            "--no-config" => a.config = ConfigChoice::Ignore,
            "-p" | "--paper" => a.paper = Some(config::parse_paper(&value()?).map_err(|e| format!("--{e}"))?),
            "-s" | "--font-size" => {
                a.font_size = Some(config::parse_number("--font-size", &value()?, 4.0, 72.0)?)
            }
            "-m" | "--margin" => a.margin = Some(config::parse_number("--margin", &value()?, 0.0, 100.0)?),
            "-t" | "--title" => a.title = Some(value()?),
            "--no-page-numbers" => a.page_numbers = Some(false),
            "--front-matter" => a.front_matter = Some(true),
            "--no-front-matter" => a.front_matter = Some(false),
            "--justify" => a.justify = Some(true),
            "--no-justify" => a.justify = Some(false),
            "-l" | "--lang" => a.lang = Some(config::parse_lang("--lang", &value()?)?),
            "--no-images" => a.images = false,
            "--filters" => {
                let path = PathBuf::from(value()?);
                a.filters = Ok(sundowner::filter::load(&path)?);
                a.filters_file = Some(path);
            }
            "-w" | "--watch" => a.watch = true,
            "-q" | "--quiet" => a.quiet = true,
            _ => return Err(format!("unknown option '{arg}' (see --help)")),
        }
    }
    if a.inputs.is_empty() {
        a.inputs.push("-".into());
    }
    if a.output.is_some() && a.inputs.len() > 1 {
        return Err("--output can only be used with a single input".into());
    }
    if a.watch && a.inputs.iter().any(|i| i == "-") {
        return Err("--watch needs input files: it cannot watch standard input".into());
    }
    if a.watch && a.output.as_deref() == Some("-") {
        return Err("--watch cannot write to standard output".into());
    }
    Ok(Some(a))
}

/// A configuration and its fonts, loaded, or why they could not be.
struct Loaded {
    result: Result<(Config, Arc<Fonts>), String>,
    /// The font files the configuration names (for --watch).
    fonts: Vec<PathBuf>,
}

/// Loaded configurations, keyed by config file (None = no config), so fonts
/// are parsed once per run.
type ConfigCache = HashMap<Option<PathBuf>, Loaded>;

fn load_config(path: Option<PathBuf>, cache: &mut ConfigCache, quiet: bool) -> &Loaded {
    cache.entry(path).or_insert_with_key(|path| {
        let Some(p) = path else {
            return Loaded {
                result: Ok((Config::default(), Fonts::builtin())),
                fonts: Vec::new(),
            };
        };
        let cfg = match config::load(p) {
            Ok(cfg) => cfg,
            Err(e) => {
                return Loaded {
                    result: Err(e),
                    fonts: Vec::new(),
                }
            }
        };
        let font_files = cfg.fonts.files().into_iter().map(Path::to_path_buf).collect();
        let result = match Fonts::load(&cfg.fonts) {
            Ok(fonts) => {
                if !quiet {
                    for w in &fonts.warnings {
                        eprintln!("sundowner: warning: {w}");
                    }
                }
                Ok((cfg, Arc::new(fonts)))
            }
            Err(e) => Err(format!("{}: {e}", p.display())),
        };
        Loaded {
            result,
            fonts: font_files,
        }
    })
}

fn build_options(
    args: &Args,
    cfg: &Config,
    fonts: Arc<Fonts>,
    filters: &sundowner::filter::Filters,
    base_dir: Option<PathBuf>,
) -> Options {
    let mut o = Options {
        fonts,
        ..Options::default()
    };
    if let Some((w, h)) = args.paper.or(cfg.paper) {
        o.page_width = w;
        o.page_height = h;
    }
    if let Some(s) = args.font_size.or(cfg.font_size) {
        o.font_size = s;
    }
    if let Some(m) = args.margin.or(cfg.margin) {
        o.margin = m * MM;
    }
    o.page_numbers = args.page_numbers.or(cfg.page_numbers).unwrap_or(true);
    o.front_matter = args.front_matter.or(cfg.front_matter);
    o.justify = args.justify.or(cfg.justify).unwrap_or(true);
    o.lang = args.lang.clone();
    o.default_lang = cfg.lang.clone();
    o.title = args.title.clone();
    o.base_dir = if args.images { base_dir } else { None };
    o.filters = filters.clone();
    // Keep a sensible text column no matter what margin and paper were chosen.
    let max_margin = (o.page_width.min(o.page_height) - 12.0 * o.font_size) / 2.0;
    o.margin = o.margin.min(max_margin.max(0.0));
    o
}

/// Write via a temporary sibling file and rename, so a failed run never
/// leaves a truncated PDF behind. The temporary file lives in the target's
/// directory, so the rename never crosses filesystems. If the directory does
/// not allow creating it (or the rename is refused), fall back to writing the
/// target directly; the whole PDF is already in memory, so only an I/O error
/// mid-write could leave a partial file.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out.pdf".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let atomic = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    match atomic {
        Ok(()) => Ok(()),
        Err(first) => {
            let _ = std::fs::remove_file(&tmp);
            let direct = (|| {
                let mut f = std::fs::File::create(path)?;
                f.write_all(data)?;
                f.sync_all()
            })();
            direct.map_err(|e| {
                std::io::Error::new(e.kind(), format!("{e} (temporary file also failed: {first})"))
            })
        }
    }
}

/// Convert one input, and return where the PDF went. `files` gets the files
/// the PDF is made from, as far as they are known, even if it fails: the
/// input, the configuration files that apply or would if they existed, the
/// fonts they name and the images the document refers to (for --watch).
fn convert_one(
    input: &str,
    args: &Args,
    cache: &mut ConfigCache,
    files: &mut Vec<PathBuf>,
) -> Result<String, String> {
    let (source, base_dir, default_out) = if input == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .lock()
            .read_to_end(&mut buf)
            .map_err(|e| format!("reading stdin: {e}"))?;
        (buf, std::env::current_dir().ok(), None)
    } else {
        let path = PathBuf::from(input);
        files.push(path.clone());
        let buf = std::fs::read(&path).map_err(|e| format!("{input}: {e}"))?;
        let dir = path
            .parent()
            .map(|p| {
                if p.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    p
                }
            })
            .map(Path::to_path_buf);
        (buf, dir, Some(path.with_extension("pdf")))
    };
    let text = String::from_utf8_lossy(&source);

    let config_path = match &args.config {
        ConfigChoice::Ignore => None,
        ConfigChoice::File(p) => {
            files.push(p.clone());
            Some(p.clone())
        }
        ConfigChoice::Nearest => {
            let candidates = base_dir.as_deref().map(config::candidates).unwrap_or_default();
            let found = candidates.last().filter(|p| p.is_file()).cloned();
            files.extend(candidates);
            found
        }
    };
    let loaded = load_config(config_path, cache, args.quiet);
    files.extend(loaded.fonts.iter().cloned());
    let (cfg, fonts) = loaded.result.clone()?;
    let filters = args.filters.as_ref().map_err(Clone::clone)?;
    let options = build_options(args, &cfg, fonts, filters, base_dir);

    let converted = match std::panic::catch_unwind(|| sundowner::convert(&text, &options)) {
        Ok(c) => c,
        Err(_) => {
            return Err(format!(
                "{input}: internal error while converting (please report this bug)"
            ))
        }
    };
    files.extend(converted.files.iter().cloned());
    if !args.quiet {
        for w in &converted.warnings {
            eprintln!("sundowner: warning: {input}: {w}");
        }
    }

    let out = match (&args.output, default_out) {
        (Some(o), _) => o.clone(),
        (None, Some(p)) => p.to_string_lossy().into_owned(),
        (None, None) => "-".into(),
    };
    if out == "-" {
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(&converted.pdf)
            .and_then(|_| stdout.flush())
            .map_err(|e| format!("writing stdout: {e}"))?;
    } else {
        if Path::new(&out) == Path::new(input) {
            return Err(format!("{input}: refusing to overwrite the input file"));
        }
        write_atomic(Path::new(&out), &converted.pdf).map_err(|e| format!("{out}: {e}"))?;
    }
    Ok(out)
}

/// How often --watch looks at the files.
const POLL: Duration = Duration::from_millis(250);
/// How long files must stay as they are before --watch converts again, so
/// that it does not read a file that an editor is still writing; and how
/// many times it waits that long for them, at most.
const SETTLE: Duration = Duration::from_millis(100);
const SETTLE_TRIES: usize = 10;

/// What --watch knows of a file: when it was last modified and its size, or
/// nothing if there is no such file (or it cannot be read).
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()))
}

/// An input, for --watch, with the files its PDF was last made from and
/// their stamps from just before.
struct Watched {
    input: String,
    files: Vec<(PathBuf, Stamp)>,
}

/// Convert an input, for --watch, and note the files its PDF is made from.
/// `before` has the stamps of files from before they were read; other files
/// are stamped after.
fn rebuild(doc: &mut Watched, args: &Args, cache: &mut ConfigCache, before: &HashMap<PathBuf, Stamp>) {
    let mut files = Vec::new();
    let result = convert_one(&doc.input, args, cache, &mut files);
    doc.files = files
        .into_iter()
        .map(|p| {
            let s = before.get(&p).copied().unwrap_or_else(|| stamp(&p));
            (p, s)
        })
        .collect();
    match result {
        Ok(out) if !args.quiet => eprintln!("sundowner: wrote {out}"),
        Ok(_) => {}
        Err(e) => eprintln!("sundowner: {e}"),
    }
}

/// Convert the inputs, then again whenever a file one was made from
/// changes, until the process is interrupted.
///
/// sundowner uses neither dependencies nor unsafe code, so it cannot use the
/// file notifications of the operating system (inotify, kqueue, FSEvents,
/// ReadDirectoryChangesW). It polls instead: it looks at the modification
/// time and size of each file a few times a second, which costs next to
/// nothing for the few files a document is made from.
fn watch(mut args: Args) -> ! {
    let mut cache = ConfigCache::new();
    let mut docs: Vec<Watched> = args
        .inputs
        .iter()
        .map(|i| Watched {
            input: i.clone(),
            files: Vec::new(),
        })
        .collect();
    let filters_file = args.filters_file.clone();
    let mut filters_stamp = filters_file.as_deref().map(stamp);
    let before = args
        .inputs
        .iter()
        .map(|i| (PathBuf::from(i), stamp(Path::new(i))))
        .collect();
    for doc in &mut docs {
        rebuild(doc, &args, &mut cache, &before);
    }
    if !args.quiet {
        eprintln!("sundowner: watching for changes (press Ctrl-C to stop)");
    }
    // The stamps of every watched file now.
    let look = |docs: &[Watched]| -> HashMap<PathBuf, Stamp> {
        let mut now = HashMap::new();
        for p in docs
            .iter()
            .flat_map(|d| d.files.iter().map(|(p, _)| p))
            .chain(&filters_file)
        {
            if !now.contains_key(p) {
                now.insert(p.clone(), stamp(p));
            }
        }
        now
    };
    loop {
        std::thread::sleep(POLL);
        let mut now = look(&docs);
        let differs = |(p, s): &(PathBuf, Stamp), now: &HashMap<PathBuf, Stamp>| now.get(p) != Some(s);
        let filters_changed = |now: &HashMap<PathBuf, Stamp>| {
            filters_file
                .as_ref()
                .is_some_and(|p| now.get(p) != filters_stamp.as_ref())
        };
        if !filters_changed(&now) && !docs.iter().flat_map(|d| &d.files).any(|f| differs(f, &now)) {
            continue;
        }
        for _ in 0..SETTLE_TRIES {
            std::thread::sleep(SETTLE);
            let again = look(&docs);
            if again == now {
                break;
            }
            now = again;
        }

        // A new filters file is for every input.
        let all = filters_changed(&now);
        if let Some(p) = filters_file.as_ref().filter(|_| all) {
            filters_stamp = now.get(p).copied();
            args.filters = sundowner::filter::load(p);
        }
        // Configurations are loaded again if they or their fonts changed,
        // or no input uses them now (they may change unwatched).
        let used: HashSet<&Path> = docs
            .iter()
            .flat_map(|d| &d.files)
            .map(|(p, _)| p.as_path())
            .collect();
        let changed: HashSet<&Path> = docs
            .iter()
            .flat_map(|d| &d.files)
            .filter(|f| differs(f, &now))
            .map(|(p, _)| p.as_path())
            .collect();
        cache.retain(|path, loaded| {
            path.as_deref().is_none_or(|p| used.contains(p))
                && !path
                    .iter()
                    .chain(&loaded.fonts)
                    .any(|p| changed.contains(p.as_path()))
        });
        for doc in &mut docs {
            if all || doc.files.iter().any(|f| differs(f, &now)) {
                rebuild(doc, &args, &mut cache, &now);
            }
        }
    }
}

fn main() -> ExitCode {
    // Internal errors are reported per file by convert_one; keep the default
    // panic message out of the user's terminal unless someone is debugging.
    if std::env::var_os("RUST_BACKTRACE").is_none() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sundowner: {e}");
            return ExitCode::from(2);
        }
    };
    if args.watch {
        watch(args);
    }
    let mut cache = ConfigCache::new();
    let mut failed = false;
    for input in &args.inputs {
        if let Err(e) = convert_one(input, &args, &mut cache, &mut Vec::new()) {
            eprintln!("sundowner: {e}");
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
