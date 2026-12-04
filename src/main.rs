//! Claude Code `Stop` hook: reads Claude's last reply aloud using the
//! operating system's built-in voice (no cloud, no API keys).
//!
//! Claude Code runs this after every reply and sends a JSON object on stdin.
//! Newer versions include the reply itself as `last_assistant_message`;
//! older ones only give `transcript_path`, a JSONL file with one event per line.
//!
//! `outloud on|off|toggle|status` switches the voice without touching settings,
//! and `outloud stop|pause|resume` controls the reply being read right now.
//! Only one reply is read at a time, across every Claude Code session.

use regex::Regex;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const MAX_CHARS: usize = 4000;
const SWITCH_WORDS: [&str; 7] = ["on", "off", "toggle", "status", "stop", "pause", "resume"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `outloud --watch <owner> <voice> <program>`: started by `speak`, see `watch`.
    if args.first().map(String::as_str) == Some("--watch") && args.len() == 4 {
        watch(&args[1], &args[2], &args[3]);
        return;
    }

    // `--session-end` runs from the SessionEnd hook: when a Claude Code
    // session closes, its voice stops right away instead of finishing.
    if args.iter().any(|a| a == "--session-end") {
        let mut input = String::new();
        let _ = io::stdin().read_to_string(&mut input);
        let hook: Value = serde_json::from_str(&input).unwrap_or_default();
        if let (Some(file), Some(session)) = (voice_file(), hook["session_id"].as_str()) {
            with_lock(|| stop_voice(&file, Some(session)));
        }
        return;
    }

    // `outloud off`, `outloud pause` etc. act on the voice and exit.
    // The last matching word wins, so `outloud toggle off` means "off".
    if let Some(word) = args
        .iter()
        .rev()
        .find(|a| SWITCH_WORDS.contains(&a.as_str()))
    {
        switch(word);
        return;
    }

    // A hook should never break Claude Code, so failures exit quietly.
    let dry_run = args.iter().any(|a| a == "--dry-run");
    if let Err(e) = run(dry_run) {
        eprintln!("outloud: {e}");
    }
}

/// outloud keeps its small state files in the home folder.
fn home_file(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(name))
}

/// The voice is off while this file exists: `~/.outloud-off`.
fn off_flag() -> Option<PathBuf> {
    home_file(".outloud-off")
}

fn is_off() -> bool {
    off_flag().is_some_and(|flag| flag.exists())
}

/// The voice is paused while this file exists: `~/.outloud-paused`.
fn paused_flag() -> Option<PathBuf> {
    home_file(".outloud-paused")
}

/// Handles `on`, `off`, `toggle`, `status`, `stop`, `pause` and `resume`.
fn switch(word: &str) {
    let (Some(flag), Some(file)) = (off_flag(), voice_file()) else {
        println!("outloud: could not find your home folder");
        return;
    };
    match word {
        "stop" => {
            with_lock(|| stop_voice(&file, None));
            println!("outloud stopped the current reply");
            return;
        }
        "pause" | "resume" => {
            let pause = word == "pause";
            let done = with_lock(|| pause_voice(&file, pause));
            println!(
                "{}",
                match (done, pause) {
                    (true, true) => "outloud paused. Run `outloud resume` to carry on.",
                    (true, false) => "outloud resumed",
                    (false, _) => "outloud is not reading anything right now",
                }
            );
            return;
        }
        _ => {}
    }
    let turn_off = match word {
        "off" => true,
        "on" => false,
        "toggle" => !flag.exists(),
        _ => flag.exists(), // "status": leave it as it is
    };
    // Errors are ignored on purpose: the line below reports what is true now.
    if turn_off {
        let _ = File::create(&flag);
        // Muting also silences the reply that is being read right now.
        with_lock(|| stop_voice(&file, None));
    } else {
        let _ = fs::remove_file(&flag);
    }
    println!("outloud is {}", if flag.exists() { "off" } else { "on" });
}

fn run(dry_run: bool) -> Result<(), Box<dyn std::error::Error>> {
    if is_off() && !dry_run {
        return Ok(());
    }

    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let hook: Value = serde_json::from_str(&input)?;

    // Prefer the reply Claude Code hands us. The transcript file can lag
    // behind: when this hook runs, the newest reply may not be written yet.
    let reply = match hook["last_assistant_message"].as_str() {
        Some(message) if !message.trim().is_empty() => message.to_string(),
        _ => {
            let path = hook["transcript_path"]
                .as_str()
                .ok_or("no last_assistant_message or transcript_path in hook input")?;
            last_reply(path)?
        }
    };

    let text = clean(&reply);
    if text.is_empty() {
        return Ok(());
    }

    if dry_run {
        println!("{:?}\n---\n{text}", speech_command());
        return Ok(());
    }
    speak(&text, hook["session_id"].as_str().unwrap_or("-"))
}

/// Finds the most recent assistant event that contains text.
/// (Tool-call-only events are skipped.)
fn last_reply(path: &str) -> io::Result<String> {
    let mut last = String::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let Ok(event) = serde_json::from_str::<Value>(&line?) else {
            continue; // ignore malformed lines
        };
        if event["type"] != "assistant" {
            continue;
        }
        let Some(blocks) = event["message"]["content"].as_array() else {
            continue;
        };
        let parts: Vec<&str> = blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        if !parts.is_empty() {
            last = parts.join("\n");
        }
    }
    Ok(last)
}

/// Removes code blocks and markdown so the voice reads only prose.
fn clean(text: &str) -> String {
    let rules = [
        (r"(?s)```.*?```", " (code block) "),           // fenced code
        (r"`([^`]*)`", "$1"),                           // inline code -> plain
        (r"\[([^\]]*)\]\([^)]*\)", "$1"),               // [label](url) -> label
        (r"<?https?://([^/\s>)]+)[^\s>)]*>?", "$1"),    // bare URL -> its host
        (r"(?m)^[ \t]*\|?[ \t:|-]*-[ \t:|-]*$\n?", ""), // table divider row |---|---|
        (r"(?m)^[ \t]*\|[ \t]*|[ \t]*\|[ \t]*$", ""),   // pipes at a row's edges
        (r"[ \t]*\|[ \t]*", ", "),                      // pipes between cells -> pause
        (r"(?m)^[ \t]*[-*+][ \t]+", ""),                // list bullets
        (r"[#*_>]+", " "),                              // headings, bold, quotes
    ];
    let mut out = text.to_string();
    for (pattern, replacement) in rules {
        out = Regex::new(pattern)
            .unwrap()
            .replace_all(&out, replacement)
            .into_owned();
    }
    out.trim().chars().take(MAX_CHARS).collect()
}

/// Picks the built-in speech command for this OS. Each reads text from stdin.
fn speech_command() -> Vec<&'static str> {
    if cfg!(target_os = "macos") {
        vec!["say"]
    } else if cfg!(windows) {
        // Windows can't freeze a process from the command line, so the voice
        // itself watches `~/.outloud-paused` and pauses while it exists.
        vec![
            "powershell",
            "-NoProfile",
            "-Command",
            "Add-Type -AssemblyName System.Speech; \
             $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $p = $s.SpeakAsync([Console]::In.ReadToEnd()); \
             $f = Join-Path $env:USERPROFILE '.outloud-paused'; \
             while (-not $p.IsCompleted) { \
               if (Test-Path $f) { if ($s.State -eq 'Speaking') { $s.Pause() } } \
               elseif ($s.State -eq 'Paused') { $s.Resume() }; \
               Start-Sleep -Milliseconds 150 }",
        ]
    } else if Command::new("espeak-ng").arg("--version").output().is_ok() {
        vec!["espeak-ng"]
    } else {
        // -w keeps spd-say running until it finishes, so a newer reply can stop it.
        vec!["spd-say", "-w", "-e"]
    }
}

/// The voice that is speaking now, across every Claude Code session:
/// `~/.outloud-voice` holds "<pid> <program> <session id>".
/// Only one voice plays at a time; a new reply from any session replaces it.
fn voice_file() -> Option<PathBuf> {
    home_file(".outloud-voice")
}

struct Voice {
    pid: String,
    program: String,
    session: String,
}

fn read_voice(file: &Path) -> Option<Voice> {
    let saved = fs::read_to_string(file).ok()?;
    let mut parts = saved.split_whitespace();
    let voice = Voice {
        pid: parts.next()?.to_string(),
        program: parts.next()?.to_string(),
        session: parts.next().unwrap_or("-").to_string(),
    };
    voice.pid.parse::<u32>().ok()?;
    Some(voice)
}

/// Runs `f` while holding `~/.outloud-lock`, so two replies that finish at
/// the same moment (from two sessions) can't both start speaking.
/// A lock left behind by a crash is ignored after a few seconds.
fn with_lock<T>(f: impl FnOnce() -> T) -> T {
    let lock = home_file(".outloud-lock");
    let mut held = false;
    if let Some(lock) = &lock {
        for _ in 0..100 {
            if fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock)
                .is_ok()
            {
                held = true;
                break;
            }
            let stale = fs::metadata(lock)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(5));
            if stale {
                let _ = fs::remove_file(lock);
            } else {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let result = f();
    if let (true, Some(lock)) = (held, &lock) {
        let _ = fs::remove_file(lock);
    }
    result
}

/// Stops the voice that is speaking now, if any. With `only_session`, it is
/// stopped only if that session started it. The program name is checked
/// first, so a finished voice whose process id was reused is left alone.
fn stop_voice(file: &Path, only_session: Option<&str>) {
    let Some(voice) = read_voice(file) else {
        let _ = fs::remove_file(file);
        return;
    };
    if only_session.is_some_and(|s| s != voice.session) {
        return;
    }
    let _ = fs::remove_file(file);
    if let Some(paused) = paused_flag() {
        let _ = fs::remove_file(paused);
    }
    if is_running(&voice.pid, &voice.program) {
        kill(&voice.pid);
    }
}

/// Pauses or resumes the voice that is speaking now. False if there is none.
fn pause_voice(file: &Path, pause: bool) -> bool {
    let Some(voice) = read_voice(file) else {
        return false;
    };
    if !is_running(&voice.pid, &voice.program) {
        return false;
    }
    if let Some(flag) = paused_flag() {
        let _ = if pause {
            File::create(flag).map(drop)
        } else {
            fs::remove_file(flag)
        };
    }
    if !cfg!(windows) {
        let signal = if pause { "-STOP" } else { "-CONT" };
        let _ = Command::new("kill").args([signal, &voice.pid]).output();
    }
    true
}

fn kill(pid: &str) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/PID", pid, "/T", "/F"])
            .output();
    } else {
        let _ = Command::new("kill").arg(pid).output();
        // A paused voice only acts on the stop once it is woken up.
        let _ = Command::new("kill").args(["-CONT", pid]).output();
    }
}

/// True if process `pid` is alive and is running `program`.
fn is_running(pid: &str, program: &str) -> bool {
    let output = if cfg!(windows) {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
    } else {
        Command::new("ps").args(["-p", pid, "-o", "comm="]).output()
    };
    let Ok(output) = output else {
        return false;
    };
    let name = String::from_utf8_lossy(&output.stdout).to_lowercase();
    // `ps` may print a full path; `tasklist` prints "powershell.exe".
    name.contains(&program.to_lowercase())
}

/// Finds the Claude Code process this hook runs under, by walking up the
/// parent processes. Unix only; None if it can't be found.
fn claude_pid() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let mut pid = std::process::id().to_string();
    for _ in 0..8 {
        let out = Command::new("ps")
            .args(["-o", "ppid=,comm=", "-p", &pid])
            .output()
            .ok()?;
        let line = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
        let (ppid, comm) = line.split_once(char::is_whitespace)?;
        if pid != std::process::id().to_string()
            && (comm.contains("claude") || comm.contains("node"))
        {
            return Some(pid);
        }
        if ppid.trim() == "1" || ppid.trim() == "0" {
            return None;
        }
        pid = ppid.trim().to_string();
    }
    None
}

/// Runs in the background next to a voice: if Claude Code is closed
/// (even by closing the terminal window), the voice is stopped too.
/// Exits as soon as the voice finishes on its own.
fn watch(owner: &str, pid: &str, program: &str) {
    while is_running(pid, program) {
        let owner_alive = Command::new("ps")
            .args(["-p", owner, "-o", "pid="])
            .output()
            .is_ok_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());
        if !owner_alive {
            if let Some(file) = voice_file() {
                with_lock(|| {
                    if read_voice(&file).is_some_and(|v| v.pid == pid) {
                        stop_voice(&file, None);
                    }
                });
            }
            return;
        }
        thread::sleep(Duration::from_millis(300));
    }
}

/// Starts the voice and returns right away, so Claude Code isn't blocked.
/// Whatever is speaking now, from this or any other session, is stopped
/// first, so only the newest reply is ever heard.
/// Text goes in over stdin (no shell), so nothing in a reply can run as a command.
fn speak(text: &str, session: &str) -> Result<(), Box<dyn std::error::Error>> {
    let cmd = speech_command();
    let file = voice_file().ok_or("could not find your home folder")?;
    let session: String = session.chars().filter(|c| !c.is_whitespace()).collect();

    let mut child = with_lock(|| {
        stop_voice(&file, None);
        let child = Command::new(cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        fs::write(&file, format!("{} {} {session}", child.id(), cmd[0]))?;
        Ok::<_, io::Error>(child)
    })?;

    if let (Some(owner), Ok(me)) = (claude_pid(), std::env::current_exe()) {
        let _ = Command::new(me)
            .args(["--watch", &owner, &child.id().to_string(), cmd[0]])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(text.as_bytes())?;
    // stdin is dropped here, closing the pipe so the voice knows the text ended.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markdown_and_code() {
        let s = clean("## Done\nFixed **the bug** in `main.rs`. See [docs](http://x).\n```rust\nfn main(){}\n```\nTests pass.");
        assert!(s.contains("Fixed  the bug  in main.rs. See docs."));
        assert!(s.contains("(code block)"));
        assert!(!s.contains("fn main"));
        assert!(!s.contains('#') && !s.contains('*'));
    }

    #[test]
    fn reads_lists_without_bullets() {
        let s = clean("Changes:\n- Added tests\n* Fixed the bug\n  + Nested item\n1. First step\nA - dash in prose stays.");
        assert_eq!(
            s,
            "Changes:\nAdded tests\nFixed the bug\nNested item\n1. First step\nA - dash in prose stays."
        );
    }

    #[test]
    fn reads_tables_as_rows_of_cells() {
        let s = clean("| Name | Status |\n| --- | :---: |\n| build | passing |\n|tests|ok|");
        assert_eq!(s, "Name, Status\nbuild, passing\ntests, ok");
        assert!(!s.contains('|') && !s.contains("---"));
    }

    #[test]
    fn reads_bare_urls_as_their_host() {
        let s = clean("Opened https://github.com/logesh-kumar/outloud/pull/3?x=1#top and <http://localhost:8080/api>.");
        assert_eq!(s, "Opened github.com and localhost:8080.");
    }

    #[test]
    fn keeps_link_labels_not_urls() {
        let s = clean("See [the PR](https://github.com/a/b/pull/1) (merged).");
        assert_eq!(s, "See the PR (merged).");
    }

    #[cfg(unix)]
    #[test]
    fn new_reply_stops_previous_voice() {
        let dir = std::env::temp_dir().join(format!("outloud-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");

        let mut voice = Command::new("sleep").arg("30").spawn().unwrap();
        fs::write(&pid_file, format!("{} sleep session-a", voice.id())).unwrap();

        // Another session closing leaves this voice alone...
        stop_voice(&pid_file, Some("session-b"));
        assert!(
            voice.try_wait().unwrap().is_none(),
            "stopped by another session"
        );
        // ...but a new reply from anywhere stops it.
        stop_voice(&pid_file, None);

        let status = voice.wait().unwrap();
        assert!(!status.success(), "previous voice should have been stopped");
        assert!(!pid_file.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn leaves_reused_pid_alone() {
        let dir = std::env::temp_dir().join(format!("outloud-test-reuse-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");

        // The saved program name does not match, as if the pid had been reused.
        let mut other = Command::new("sleep").arg("1").spawn().unwrap();
        fs::write(&pid_file, format!("{} espeak-ng", other.id())).unwrap();
        stop_voice(&pid_file, None);

        assert!(
            other.wait().unwrap().success(),
            "unrelated process was killed"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn pause_and_resume_freeze_the_voice() {
        let dir = std::env::temp_dir().join(format!("outloud-test-pause-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let mut voice = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = voice.id().to_string();
        fs::write(&pid_file, format!("{pid} sleep s")).unwrap();
        let state = || {
            let out = Command::new("ps")
                .args(["-p", &pid, "-o", "stat="])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        assert!(pause_voice(&pid_file, true));
        thread::sleep(Duration::from_millis(100));
        assert!(state().starts_with('T'), "not paused: {}", state());
        assert!(pause_voice(&pid_file, false));
        thread::sleep(Duration::from_millis(100));
        assert!(!state().starts_with('T'), "not resumed: {}", state());

        // A paused voice can still be stopped.
        pause_voice(&pid_file, true);
        stop_voice(&pid_file, None);
        assert!(!voice.wait().unwrap().success());
        assert!(!pause_voice(&pid_file, true), "nothing left to pause");
        fs::remove_dir_all(&dir).unwrap();
    }
}
