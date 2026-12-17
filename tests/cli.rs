//! The `audiohash` command, run for real.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_audiohash"))
}

/// A fresh empty folder under the system temp folder.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("audiohash-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A link from `link` to the folder `target`: a symlink on Unix, a junction
/// on Windows (junctions don't need admin rights).
fn dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

#[test]
fn recursive_walk_ignores_link_loops() {
    let dir = scratch("loop");
    let p = pcm(2, 44100, 16, 100, 1);
    std::fs::create_dir_all(dir.join("a")).unwrap();
    std::fs::write(dir.join("a").join("one.wav"), wav(&p, WavOpts::default())).unwrap();
    // Two links back up: following them would double the work at every level.
    let linked =
        dir_link(&dir, &dir.join("a").join("up1")) && dir_link(&dir, &dir.join("a").join("up2"));

    let out = bin().arg("-r").arg(&dir).output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.contains("one.wav"));
    assert!(linked, "couldn't make the links, so this didn't test much");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn check_round_trip_and_tamper() {
    let dir = scratch("check");
    let p = pcm(2, 44100, 16, 100, 2);
    let file = dir.join("track.wav");
    std::fs::write(&file, wav(&p, WavOpts::default())).unwrap();

    let out = bin().arg(&file).output().unwrap();
    assert!(out.status.success());
    let list = dir.join("list.ah");
    std::fs::write(&list, &out.stdout).unwrap();
    assert!(bin().arg("--check").arg(&list).status().unwrap().success());

    // Same tags-only change: still passes. Different audio: fails.
    let mut retagged = wav(&p, WavOpts::default());
    let riff = u32::from_le_bytes(retagged[4..8].try_into().unwrap());
    let extra = b"LIST\x04\x00\x00\x00INFO";
    retagged.extend(extra);
    retagged[4..8].copy_from_slice(&(riff + extra.len() as u32).to_le_bytes());
    std::fs::write(&file, &retagged).unwrap();
    assert!(bin().arg("--check").arg(&list).status().unwrap().success());

    std::fs::write(&file, wav(&pcm(2, 44100, 16, 100, 3), WavOpts::default())).unwrap();
    let out = bin().arg("--check").arg(&list).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("FAILED"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn names_with_newlines_cant_forge_lines() {
    let dir = scratch("names");
    let p = pcm(2, 44100, 16, 100, 4);
    // A name built to look like a second hash line once printed. It can't
    // hold a slash, or it'd be a path into folders that aren't there.
    let evil = format!("x\nah1:stream:blake3:{}  secret.wav", "00".repeat(32));
    std::fs::write(dir.join(&evil), wav(&p, WavOpts::default())).unwrap();

    let out = bin().arg("-r").arg(&dir).output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    assert!(stdout.starts_with('\\'));

    let list = dir.join("list.ah");
    std::fs::write(&list, &stdout).unwrap();
    let out = bin().arg("--check").arg(&list).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
