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
from standard input.

Options:
  -m, --mode <MODE>       file, stream or pcm [default: stream]
  -a, --algorithm <ALG>   blake3 or sha256 [default: blake3]
  -r, --recursive         hash the audio files inside directories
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

fn walk(dir: &Path, out: &mut Vec<PathBuf>, errors: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            errors.push(format!("{}: {e}", dir.display()));
            return;
        }
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            walk(&p, out, errors);
        } else {
            out.push(p);
        }
    }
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
                errors.push(format!("{}: is a directory (use -r)", p.display()));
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
                let _ = writeln!(out, "{h}  {}", job.path.display());
            }
        }
        Err(Error::UnknownFormat | Error::NoAudio) if !job.named => {}
        Err(Error::Lossy(_)) if !job.named => lossy += 1,
        Err(e) => {
            let _ = out.flush();
            eprintln!("audiohash: {}: {e}", job.path.display());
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
                let _ = writeln!(out, "  {}", p.display());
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
                    eprintln!("audiohash: {}: {e}", list.display());
                    failed = true;
                    continue;
                }
            }
        };
        for (n, line) in reader.lines().enumerate() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("audiohash: {}: {e}", list.display());
                    failed = true;
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let parsed = line
                .split_once("  ")
                .and_then(|(h, p)| Some((h.parse::<AudioHash>().ok()?, p)));
            match parsed {
                Some((hash, path)) => {
                    jobs.push(Job {
                        path: PathBuf::from(path),
                        named: true,
                        options: Options::new().mode(hash.mode()).algorithm(hash.algorithm()),
                    });
                    expected.push(hash);
                }
                None => {
                    eprintln!("audiohash: {}:{}: not a hash line", list.display(), n + 1);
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
                    let _ = writeln!(out, "{}: OK", job.path.display());
                }
            }
            Ok(_) => {
                let _ = writeln!(out, "{}: FAILED", job.path.display());
                mismatches += 1;
            }
            Err(e) => {
                let _ = writeln!(out, "{}: FAILED ({e})", job.path.display());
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
