//! What Setup chose for the last recording, kept in the data directory
//! (`setup.txt`) so `R` records with it again; and the default decider the
//! engines screen's `d` keeps (`engines.txt`), which each new Setup starts
//! with.
//!
//! The library database holds each track's source as a display name
//! (`mic`, `system audio`, or a pinned device's node name), which can't
//! tell a default from a device that happens to be named `mic`. This file
//! keeps the choice itself, and what to listen to, the subject and the
//! decider as well. The format is lines of text, the first naming the
//! format:
//!
//! ```text
//! nota setup 1
//! listen both
//! system default
//! microphone device alsa_input.usb-Seiren_Mini
//! subject pack 3f…(64 hex digits)… pharmacy 2026.11
//! also pack 8a…(64 hex digits)… chemistry 2
//! decider claude
//! ```
//!
//! A line that's missing is the default (the system audio, on the default
//! devices, the local decider), and a missing subject is none remembered.
//! `subject none` is a choice of none. A subject of several packs names
//! the first on the `subject` line and each of the rest, in order, on an
//! `also` line, so a version that knows only one pack reads the first.
//! Lines with a name this version
//! doesn't know are skipped, so a later version can add some. In a
//! device's name, `\` is written `\\`, a line break `\n` and a carriage
//! return `\r`, as in a session's kept row; a pack is written as a
//! session's choice writes it ([`crate::choice`]).
//!
//! `R` repeats the last recording's subject and decider; Setup starts from
//! the last subject but the default decider, so a decider chosen for one
//! recording isn't kept for the next unless `d` made it the default.
//! `engines.txt` is `nota engines 1` and a `decider` line.

use std::io;
use std::path::Path;

use nota_core::recorder::{Input, Setup};
use nota_recorder::fs::{Fs, FsFile as _};
use nota_tui::Listen;

use crate::choice::{
    ChosenPack, Decider, MAX_PACK_LINE, MAX_PACKS, SessionChoice, pack_text, parse_pack,
};
use crate::library::kept::{escape, unescape};

/// The file's name in the data directory.
const FILE: &str = "setup.txt";

/// The first line.
const HEADER: &str = "nota setup 1";

/// The default decider's file in the data directory.
const DEFAULT_FILE: &str = "engines.txt";

/// Its first line.
const DEFAULT_HEADER: &str = "nota engines 1";

/// The longest file read: a few lines, and one for each pack, up to
/// [`MAX_PACKS`] of them, as a session's choice allows. A pack's line is
/// at most [`MAX_PACK_LINE`] bytes.
const MAX_LEN: usize = 16 * 1024 + MAX_PACKS * MAX_PACK_LINE;

/// What Setup chose: what to listen to, and each source's device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Remembered {
    /// What to listen to.
    pub(super) listen: Listen,
    /// Where the system audio is recorded from.
    pub(super) system: Input,
    /// Where the microphone is recorded from.
    pub(super) microphone: Input,
    /// The subject, or `None` if none is remembered (a file from before
    /// Setup chose one).
    pub(super) subject: Option<Subject>,
    /// The decider.
    pub(super) decider: Decider,
}

/// A subject Setup chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Subject {
    /// No pack.
    None,
    /// These packs, one or more, in the order chosen, no two with one
    /// name.
    Packs(Vec<ChosenPack>),
}

impl Subject {
    /// `packs` as a subject: none if there are none. A pack named as one
    /// before it (the same pack, or another version of it) is left out,
    /// since a session uses one version of each pack.
    pub(super) fn of(packs: Vec<ChosenPack>) -> Self {
        let mut kept: Vec<ChosenPack> = Vec::new();
        for pack in packs {
            if !kept.iter().any(|k| k.name == pack.name) {
                kept.push(pack);
            }
        }
        if kept.is_empty() {
            Self::None
        } else {
            Self::Packs(kept)
        }
    }

    /// The packs, in the order chosen; none for none.
    pub(super) fn packs(&self) -> &[ChosenPack] {
        match self {
            Self::None => &[],
            Self::Packs(packs) => packs,
        }
    }
}

impl Remembered {
    /// Both sources, on the default devices, no subject remembered and the
    /// local decider: what a first recording gets.
    pub(super) const fn both() -> Self {
        Self {
            listen: Listen::Both,
            system: Input::Default,
            microphone: Input::Default,
            subject: None,
            decider: Decider::Local,
        }
    }

    /// What the session keeps of this: its packs, if any are remembered,
    /// and its decider.
    pub(super) fn choice(&self) -> SessionChoice {
        SessionChoice {
            packs: self
                .subject
                .as_ref()
                .map_or_else(Vec::new, |subject| subject.packs().to_vec()),
            decider: self.decider,
            // The app fills in the endpoint's address as it starts.
            endpoint: None,
        }
    }

    /// The setup that records `title` as this chose: a source not listened
    /// to has no track.
    pub(super) fn setup(&self, title: String) -> Setup {
        let (mic, system) = match self.listen {
            Listen::System => (false, true),
            Listen::Microphone => (true, false),
            Listen::Both => (true, true),
        };
        Setup {
            title,
            mic: mic.then(|| self.microphone.clone()),
            system: system.then(|| self.system.clone()),
        }
    }
}

/// The name `file` is written under first: this process's own, so two
/// notas saving at once never rename each other's half-written file.
fn partial_name(file: &str) -> String {
    format!("{file}.{}.partial", std::process::id())
}

/// Writes `remembered` into `dir`, the data directory, on `fs`: written
/// under another name, synced, renamed into place and the directory
/// synced, so a crash leaves the whole file or the one before. A crash
/// leaves its partial file behind, a few lines long.
///
/// # Errors
///
/// If any step of the write fails.
pub(super) fn write<F: Fs>(fs: &F, dir: &Path, remembered: &Remembered) -> io::Result<()> {
    write_file(fs, dir, FILE, &encode(remembered))
}

/// Keeps `decider` as the default in `dir`, the data directory, on `fs`,
/// written as [`write()`] writes.
///
/// # Errors
///
/// If any step of the write fails.
pub(super) fn write_default<F: Fs>(fs: &F, dir: &Path, decider: Decider) -> io::Result<()> {
    let text = format!("{DEFAULT_HEADER}\ndecider {}\n", decider.as_str());
    write_file(fs, dir, DEFAULT_FILE, &text)
}

/// The default decider kept in `dir` on `fs`: `Ok(None)` if there's no
/// file, or it doesn't parse or is longer than any nota writes, so the
/// local decider stands in.
///
/// # Errors
///
/// If the file is there but can't be read, which may pass.
pub(super) fn read_default<F: Fs>(fs: &F, dir: &Path) -> io::Result<Option<Decider>> {
    match fs.read(&dir.join(DEFAULT_FILE)) {
        Ok(bytes) if bytes.len() > MAX_LEN => Ok(None),
        Ok(bytes) => Ok(decode_default(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The default decider the file's `bytes` name.
fn decode_default(bytes: &[u8]) -> Result<Decider, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not text: {e}"))?;
    let mut lines = text.split_terminator('\n');
    if lines.next() != Some(DEFAULT_HEADER) {
        return Err("not a default decider".to_owned());
    }
    let mut found = None;
    for line in lines {
        if let Some(name) = line.strip_prefix("decider ") {
            if found.is_some() {
                return Err("decider twice".to_owned());
            }
            found = Some(Decider::parse(name)?);
        }
    }
    found.ok_or_else(|| "no decider".to_owned())
}

/// Writes `text` as `name` in `dir` on `fs`: written under another name,
/// synced, renamed into place and the directory synced.
fn write_file<F: Fs>(fs: &F, dir: &Path, name: &str, text: &str) -> io::Result<()> {
    let partial = dir.join(partial_name(name));
    // A write that failed may have left this name.
    match fs.remove(&partial) {
        Ok(()) => fs.sync_dir(dir)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = fs.create(&partial)?;
    file.write_all(text.as_bytes())?;
    file.sync()?;
    drop(file);
    fs.rename(&partial, &dir.join(name))?;
    fs.sync_dir(dir)
}

/// What Setup last chose, from `dir` on `fs`. `Ok(None)` if there's no
/// file, or it doesn't parse or is longer than any nota writes: the last
/// recording's tracks stand in for it.
///
/// # Errors
///
/// If the file is there but can't be read, which may pass.
pub(super) fn read<F: Fs>(fs: &F, dir: &Path) -> io::Result<Option<Remembered>> {
    match fs.read(&dir.join(FILE)) {
        Ok(bytes) if bytes.len() > MAX_LEN => Ok(None),
        Ok(bytes) => Ok(decode(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `remembered` as the file holds it.
fn encode(remembered: &Remembered) -> String {
    let listen = match remembered.listen {
        Listen::System => "system",
        Listen::Microphone => "microphone",
        Listen::Both => "both",
    };
    let input = |name: &str, input: &Input| match input {
        Input::Default => format!("{name} default"),
        Input::Device(node) => format!("{name} device {}", escape(node)),
    };
    let mut lines = vec![
        HEADER.to_owned(),
        format!("listen {listen}"),
        input("system", &remembered.system),
        input("microphone", &remembered.microphone),
    ];
    match remembered.subject.as_ref().map(Subject::packs) {
        Some([]) => lines.push("subject none".to_owned()),
        Some([first, rest @ ..]) => {
            lines.push(format!("subject pack {}", pack_text(first)));
            lines.extend(
                rest.iter()
                    .map(|pack| format!("also pack {}", pack_text(pack))),
            );
        }
        None => {}
    }
    lines.push(format!("decider {}", remembered.decider.as_str()));
    lines.push(String::new());
    lines.join("\n")
}

/// What the file's `bytes` hold.
fn decode(bytes: &[u8]) -> Result<Remembered, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not text: {e}"))?;
    let mut lines = text.split_terminator('\n');
    match lines.next() {
        Some(HEADER) => {}
        Some(other) => return Err(format!("unknown format {other:?}")),
        None => return Err("empty".to_owned()),
    }
    let mut remembered = Remembered {
        listen: Listen::System,
        ..Remembered::both()
    };
    let mut seen = Vec::new();
    let mut also = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(' ').unwrap_or((line, ""));
        if name == "also" {
            also.push(also_pack(value, also.len())?);
            continue;
        }
        if !["listen", "system", "microphone", "subject", "decider"].contains(&name) {
            continue;
        }
        if seen.contains(&name) {
            return Err(format!("{name} twice"));
        }
        seen.push(name);
        match name {
            "listen" => remembered.listen = listen(value)?,
            "system" => remembered.system = input(value)?,
            "subject" => remembered.subject = Some(subject(value)?),
            "decider" => remembered.decider = Decider::parse(value)?,
            _ => remembered.microphone = input(value)?,
        }
    }
    if !also.is_empty() {
        remembered.subject = Some(with_also(remembered.subject, also)?);
    }
    Ok(remembered)
}

/// The pack an `also` line's `value` names, when `count` came before it.
fn also_pack(value: &str, count: usize) -> Result<ChosenPack, String> {
    // The subject's own pack is one more.
    if count + 1 >= MAX_PACKS {
        return Err(format!("more than {MAX_PACKS} packs"));
    }
    match value.strip_prefix("pack ") {
        Some(pack) => parse_pack(pack),
        None => Err(format!("not a pack: {value:?}")),
    }
}

/// `subject` with the `also` lines' packs after its own: they need a
/// subject of packs, and no pack name may come twice, as a session uses
/// one version of each pack.
fn with_also(subject: Option<Subject>, also: Vec<ChosenPack>) -> Result<Subject, String> {
    let Some(Subject::Packs(mut packs)) = subject else {
        return Err("also packs without a subject pack".to_owned());
    };
    for pack in also {
        if packs.iter().any(|p| p.name == pack.name) {
            return Err(format!("pack {} twice", pack.name));
        }
        packs.push(pack);
    }
    Ok(Subject::Packs(packs))
}

/// What `value` says to listen to.
fn listen(value: &str) -> Result<Listen, String> {
    match value {
        "system" => Ok(Listen::System),
        "microphone" => Ok(Listen::Microphone),
        "both" => Ok(Listen::Both),
        other => Err(format!("not something to listen to: {other:?}")),
    }
}

/// The subject `value` says: `none`, or `pack` and the first pack.
fn subject(value: &str) -> Result<Subject, String> {
    if value == "none" {
        return Ok(Subject::None);
    }
    match value.strip_prefix("pack ") {
        Some(pack) => Ok(Subject::Packs(vec![parse_pack(pack)?])),
        None => Err(format!("not a subject: {value:?}")),
    }
}

/// The input `value` says: `default`, or `device` and a node name.
fn input(value: &str) -> Result<Input, String> {
    if value == "default" {
        return Ok(Input::Default);
    }
    match value.strip_prefix("device ") {
        Some(node) if !node.is_empty() => Ok(Input::Device(unescape(node)?)),
        _ => Err(format!("not an input: {value:?}")),
    }
}

#[cfg(test)]
mod tests;
