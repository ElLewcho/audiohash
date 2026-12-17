//! The `audiohash` command: hash files, check hashes, find duplicates.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

use audiohash::{Algorithm, AudioHash, Error, Mode, Options};

const HELP: &str = "\
audiohash: hash the audio, not the tags

Usage: audiohash [OPTIONS] <PATH>...

Prints one line per file: the hash, two spaces, then the path. Use - to read
from standard input. A path with a newline or control character in it gets
escaped the way sha256sum does it, with a backslash at the start of the line.

Options:
  -m, --mode <MODE>       file, stream or pcm [default: stream]
  -a, --algorithm <ALG>   blake3 or sha256 [default: blake3]
  -r, --recursive         hash the audio files inside directories (links
                          aren't followed)
  -d, --dupes             only print groups of files that share a hash
  -c, --check             read hashes from the given files and check them
  -q, --quiet             with --check, only print files that don't match
  -j, --jobs <N>          files to hash at once [default: number of CPUs]
  -h, --help              print this help
  -V, --version           print the version

Modes:
  file     every byte, like b3sum or sha256sum
  stream   the encoded audio, whatever the tags say
  pcm      the decoded samples, matching across WAV, AIFF, FLAC and ALAC

Exit status is 0 when everything worked, 1 if any file failed or didn't
match, and 2 for a usage mistake.
";

struct Args {
    options: Options,
    recursive: bool,
    dupes: bool,
    check: bool,
    quiet: bool,
    jobs: usize,
    paths: Vec<PathBuf>,
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("audiohash: {msg}\nTry 'audiohash --help' for more.");
    ExitCode::from(2)
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        options: Options::new(),
        recursive: false,
        dupes: false,
        check: false,
        quiet: false,
        jobs: thread::available_parallelism().map_or(4, |n| n.get()),
        paths: Vec::new(),
    };
    let mut it = std::env::args_os().skip(1);
    let mut only_paths = false;
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        if only_paths || s == "-" || !s.starts_with('-') {
            args.paths.push(PathBuf::from(arg));
            continue;
        }
        // --opt=value and -o value both work.
        let (flag, inline) = match s.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (s.to_string(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .map(|v| v.to_string_lossy().into_owned())
                    .ok_or_else(|| format!("{name} needs a value")),
            }
        };
        match flag.as_str() {
            "--" => only_paths = true,
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("audiohash {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-m" | "--mode" => {
                let v = value("--mode")?;
                args.options = args
                    .options
                    .mode(v.parse::<Mode>().map_err(|e| e.to_string())?);
            }
            "-a" | "--algorithm" => {
                let v = value("--algorithm")?;
                args.options = args
                    .options
                    .algorithm(v.parse::<Algorithm>().map_err(|e| e.to_string())?);
            }
            "-j" | "--jobs" => {
                let v = value("--jobs")?;
                args.jobs = v
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("--jobs wants a number above 0, not {v:?}"))?;
            }
            "-r" | "--recursive" => args.recursive = true,
            "-d" | "--dupes" => args.dupes = true,
            "-c" | "--check" => args.check = true,
            "-q" | "--quiet" => args.quiet = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    if args.paths.is_empty() {
        return Err("no files given".into());
    }
    if args.check && args.dupes {
        return Err("--check and --dupes don't go together".into());
    }
    Ok(Some(args))
}

/// A file to hash, and whether it was named directly (so errors about it
/// matter) or found by walking a directory (so non-audio files are skipped
/// quietly).
struct Job {
    path: PathBuf,
    named: bool,
    options: Options,
}

/// Every file under `root`, sorted, depth first. Links (symlinks, and
/// junctions on Windows) are skipped: following them can go round in circles
/// for ever, and a link to a file would only show up as its own duplicate.
fn walk(root: &Path, out: &mut Vec<PathBuf>, errors: &mut Vec<String>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                errors.push(format!("{}: {e}", shown(&dir)));
                continue;
            }
        };
        let mut found = Vec::new();
        for entry in entries {
            match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                Ok(f) => found.push(f),
                Err(e) => errors.push(format!("{}: {e}", shown(&dir))),
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let mut dirs = Vec::new();
        for (path, kind) in found {
            if kind.is_symlink() {
                continue;
            } else if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                out.push(path);
            }
        }
        // Files in a folder come before its subfolders, which go in name order.
        stack.extend(dirs.into_iter().rev());
    }
}

// ---------------------------------------------------------------- names

/// A path's bytes. Unix paths can be any bytes; Windows paths are UTF-16,
/// which is near enough always valid Unicode.
#[cfg(unix)]
fn path_bytes(p: &Path) -> std::borrow::Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    std::borrow::Cow::Borrowed(p.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_bytes(p: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Owned(p.to_string_lossy().into_owned().into_bytes())
}

#[cfg(unix)]
fn path_from_bytes(b: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(b)))
}

#[cfg(not(unix))]
fn path_from_bytes(b: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(b).ok().map(PathBuf::from)
}

/// Escape text the way `sha256sum` does, and say whether anything needed it.
/// Backslashes only get doubled when something else needed escaping, so
/// ordinary Windows paths come out as they are.
fn escape(bytes: &[u8]) -> (bool, String) {
    let needs = |c: char| c.is_control();
    let mut dirty = false;
    for chunk in bytes.utf8_chunks() {
        if !chunk.invalid().is_empty() || chunk.valid().chars().any(needs) {
            dirty = true;
            break;
        }
    }
    if !dirty {
        return (false, String::from_utf8_lossy(bytes).into_owned());
    }
    let mut s = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => s.push_str("\\\\"),
                '\n' => s.push_str("\\n"),
                '\r' => s.push_str("\\r"),
                c if needs(c) => {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        s.push_str(&format!("\\x{b:02x}"));
                    }
                }
                c => s.push(c),
            }
        }
        for b in chunk.invalid() {
            s.push_str(&format!("\\x{b:02x}"));
        }
    }
    (true, s)
}

fn unescape(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut it = s.bytes();
    while let Some(b) = it.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match it.next()? {
            b'\\' => out.push(b'\\'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b'x' => {
                let hi = (it.next()? as char).to_digit(16)?;
                let lo = (it.next()? as char).to_digit(16)?;
                out.push((hi * 16 + lo) as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A path for a message: safe to put on a terminal.
fn shown(p: &Path) -> String {
    escape(&path_bytes(p)).1
}

/// An error message for the terminal. Some messages quote bytes from the
/// file, and those mustn't be able to send control codes.
fn clean(e: &dyn std::fmt::Display) -> String {
    escape(e.to_string().as_bytes()).1
}

/// One line of a hash list: `<hash>  <path>`, with a leading backslash if the
/// path had to be escaped.
fn hash_line(h: &AudioHash, p: &Path) -> String {
    match escape(&path_bytes(p)) {
        (false, name) => format!("{h}  {name}"),
        (true, name) => format!("\\{h}  {name}"),
    }
}

fn parse_hash_line(line: &str) -> Option<(AudioHash, PathBuf)> {
    let (escaped, line) = match line.strip_prefix('\\') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (hash, name) = line.split_once("  ")?;
    let hash = hash.parse().ok()?;
    let path = if escaped {
        path_from_bytes(unescape(name)?)?
    } else {
        PathBuf::from(name)
    };
    Some((hash, path))
}

fn hash_one(job: &Job) -> Result<AudioHash, Error> {
    if job.path == Path::new("-") {
        let mut buf = Vec::new();
        io::stdin().lock().read_to_end(&mut buf)?;
        return audiohash::hash_bytes(&buf, job.options);
    }
    audiohash::hash_with(&job.path, job.options)
}

/// Hash every job on `n` threads, calling `done` in job order as results
/// come in.
fn run(jobs: &[Job], n: usize, mut done: impl FnMut(&Job, Result<AudioHash, Error>)) {
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..n.min(jobs.len()) {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    if tx.send((i, hash_one(job))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut waiting = BTreeMap::new();
        let mut want = 0;
        for (i, r) in rx {
            waiting.insert(i, r);
            while let Some(r) = waiting.remove(&want) {
                done(&jobs[want], r);
                want += 1;
            }
        }
    });
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => return usage(&msg),
    };
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut failed = false;

    if args.check {
        return check(&args, &mut out);
    }

    let mut jobs = Vec::new();
    let mut errors = Vec::new();
    for p in &args.paths {
        if p.is_dir() {
            if !args.recursive {
                errors.push(format!("{}: is a directory (use -r)", shown(p)));
                continue;
            }
            let mut found = Vec::new();
            walk(p, &mut found, &mut errors);
            jobs.extend(found.into_iter().map(|path| Job {
                path,
                named: false,
                options: args.options,
            }));
        } else {
            jobs.push(Job {
                path: p.clone(),
                named: true,
                options: args.options,
            });
        }
    }
    for e in &errors {
        eprintln!("audiohash: {e}");
        failed = true;
    }

    let mut groups: HashMap<AudioHash, Vec<PathBuf>> = HashMap::new();
    let mut order: Vec<AudioHash> = Vec::new();
    let mut lossy = 0;
    run(&jobs, args.jobs, |job, r| match r {
        Ok(h) => {
            if args.dupes {
                let paths = groups.entry(h.clone()).or_default();
                if paths.is_empty() {
                    order.push(h);
                }
                paths.push(job.path.clone());
            } else {
                let _ = writeln!(out, "{}", hash_line(&h, &job.path));
            }
        }
        Err(Error::UnknownFormat | Error::NoAudio) if !job.named => {}
        Err(Error::Lossy(_)) if !job.named => lossy += 1,
        Err(e) => {
            let _ = out.flush();
            eprintln!("audiohash: {}: {}", shown(&job.path), clean(&e));
            failed = true;
        }
    });

    if args.dupes {
        let mut first = true;
        for h in order {
            let paths = &groups[&h];
            if paths.len() < 2 {
                continue;
            }
            if !first {
                let _ = writeln!(out);
            }
            first = false;
            let _ = writeln!(out, "{h}");
            for p in paths {
                let _ = writeln!(out, "  {}", shown(p));
            }
        }
    }
    let _ = out.flush();
    if lossy > 0 {
        eprintln!("audiohash: skipped {lossy} lossy files (pcm mode only hashes lossless audio)");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `--check`: each line of each list is `<hash>  <path>`, as printed by a
/// normal run. The mode and algorithm come from the hash itself.
fn check(args: &Args, out: &mut impl Write) -> ExitCode {
    let mut jobs = Vec::new();
    let mut expected = Vec::new();
    let mut failed = false;
    for list in &args.paths {
        let reader: Box<dyn BufRead> = if list == Path::new("-") {
            Box::new(io::BufReader::new(io::stdin()))
        } else {
            match std::fs::File::open(list) {
                Ok(f) => Box::new(io::BufReader::new(f)),
                Err(e) => {
                    eprintln!("audiohash: {}: {e}", shown(list));
                    failed = true;
                    continue;
                }
            }
        };
        for (n, line) in reader.lines().enumerate() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("audiohash: {}: {e}", shown(list));
                    failed = true;
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match parse_hash_line(&line) {
                Some((hash, path)) => {
                    jobs.push(Job {
                        path,
                        named: true,
                        options: Options::new().mode(hash.mode()).algorithm(hash.algorithm()),
                    });
                    expected.push(hash);
                }
                None => {
                    eprintln!("audiohash: {}:{}: not a hash line", shown(list), n + 1);
                    failed = true;
                }
            }
        }
    }

    let mut index = 0;
    let mut mismatches = 0;
    run(&jobs, args.jobs, |job, r| {
        let want = &expected[index];
        index += 1;
        match r {
            Ok(h) if &h == want => {
                if !args.quiet {
                    let _ = writeln!(out, "{}: OK", shown(&job.path));
                }
            }
            Ok(_) => {
                let _ = writeln!(out, "{}: FAILED", shown(&job.path));
                mismatches += 1;
            }
            Err(e) => {
                let _ = writeln!(out, "{}: FAILED ({})", shown(&job.path), clean(&e));
                mismatches += 1;
            }
        }
    });
    let _ = out.flush();
    if mismatches > 0 {
        eprintln!("audiohash: {mismatches} of {} didn't match", jobs.len());
    }
    if failed || mismatches > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in ["track.flac", r"C:\Music\a b\01.mp3", "café 🎵.wav"] {
            assert_eq!(escape(name.as_bytes()), (false, name.to_string()));
        }
    }

    #[test]
    fn awkward_names_round_trip() {
        let names: [&[u8]; 5] = [
            b"two\nlines.mp3",
            b"back\\slash\rand return",
            b"\x1b[2Jclear screen.wav",
            b"not utf8 \xff\xfe.flac",
            b"tab\there",
        ];
        for name in names {
            let (dirty, text) = escape(name);
            assert!(dirty);
            assert!(!text.chars().any(|c| c.is_control()), "{text:?}");
            assert_eq!(unescape(&text).as_deref(), Some(name));
        }
    }

    #[test]
    fn hash_lines_round_trip() {
        let h: AudioHash = format!("ah1:stream:blake3:{}", "ab".repeat(32))
            .parse()
            .unwrap();
        let plain = Path::new("dir/track.flac");
        let line = hash_line(&h, plain);
        assert!(!line.starts_with('\\'));
        assert_eq!(
            parse_hash_line(&line),
            Some((h.clone(), plain.to_path_buf()))
        );

        let odd = Path::new("dir/two\nlines.flac");
        let line = hash_line(&h, odd);
        assert!(line.starts_with('\\') && !line.contains('\n'));
        assert_eq!(parse_hash_line(&line), Some((h, odd.to_path_buf())));
    }

    #[test]
    fn bad_escapes_are_rejected() {
        for bad in ["trailing\\", "\\q", "\\x1", "\\xzz"] {
            assert_eq!(unescape(bad), None, "{bad:?}");
        }
    }
}
