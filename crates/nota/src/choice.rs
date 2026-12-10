//! What a session was set up with beyond its audio: the term packs Setup's
//! Subject chose and the decider the engines screen chose. It's kept in
//! the session's directory (`choice.txt`) as the recording starts, so
//! clean-up uses that choice however the session reaches it, a session a
//! crash left and salvage adopted included.
//!
//! The library database learns the packs from this file when the session's
//! terms are first read (clean-up's hotword list, or clean-up itself), not
//! while it records: the database's session row is added by the recorder's
//! first write, and a pack that can't be recorded must never hold up audio.
//!
//! The format is lines of text, the first naming the format:
//!
//! ```text
//! nota choice 1
//! decider claude
//! pack 3f…(64 hex digits)… pharmacy 2026.11
//! ```
//!
//! A session that chose the settings' endpoint also keeps the address it
//! was chosen at, escaped as a pack's name is (`endpoint
//! http://localhost:8002/v1`), so clean-up never sends its transcript to
//! another server the settings name later.
//!
//! A pack line holds the pack's digest, then its name and version, each
//! with `\` written `\\`, a space `\s`, a tab `\t`, a line break `\n` and a
//! carriage return `\r`. Packs are in the order chosen; no pack line is a
//! choice of none. A missing decider line is the local decider. Lines with
//! a name this version doesn't know are skipped, so a later version can add
//! some. A session with no file (from before Setup chose these, or from
//! `nota record`) chose no packs and the local decider.

use std::io;
use std::path::Path;

use nota_recorder::fs::{Fs, FsFile as _};
use nota_store::Pack;
use nota_store::packs::MAX_TEXT;

/// The file's name in the session's directory.
const FILE: &str = "choice.txt";

/// The name it's written under first.
const PARTIAL: &str = "choice.txt.partial";

/// The first line.
const HEADER: &str = "nota choice 1";

/// The longest file read: a few lines, and one for each pack, up to
/// [`MAX_PACKS`] of them, each at most [`MAX_PACK_LINE`] bytes.
const MAX_LEN: usize = 64 * 1024 + MAX_PACKS * MAX_PACK_LINE;

/// The longest line naming a pack, in bytes: its name (`pack`, or Setup's
/// `also pack`), the 64-digit digest, and the pack's name and version,
/// each at most [`MAX_TEXT`] characters of at most four bytes, which is
/// also more than escaping can make of them.
pub(crate) const MAX_PACK_LINE: usize = 16 + 64 + 2 * 4 * MAX_TEXT + 3;

/// The most packs a file may name: far more than anyone installs (the
/// installed folder is read up to 256), and a bound on what's parsed.
pub(crate) const MAX_PACKS: usize = 256;

/// The decider a session's clean-up asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) enum Decider {
    /// The local model the settings describe.
    #[default]
    Local,
    /// The user's own `claude -p`: the transcript leaves the machine.
    Claude,
    /// The user's own `codex exec`: the transcript leaves the machine.
    Codex,
    /// The OpenAI-compatible server the settings name: on this machine or
    /// not, as its address says.
    Endpoint,
}

impl Decider {
    /// Every decider, in the order the engines screen lists them: the
    /// endpoint last, since it's listed only when the settings name one.
    pub(crate) const ALL: [Self; 4] = [Self::Local, Self::Claude, Self::Codex, Self::Endpoint];

    /// Its name in nota's own files.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Endpoint => "endpoint",
        }
    }

    /// The decider named `name` in nota's own files.
    pub(crate) fn parse(name: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|d| d.as_str() == name)
            .ok_or_else(|| format!("not a decider: {name:?}"))
    }
}

/// A pack a session chose, as the file names it: enough to find it among
/// the installed packs, and to say which it was if it's gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChosenPack {
    /// The manifest's name.
    pub(crate) name: String,
    /// The manifest's version.
    pub(crate) version: String,
    /// The digest of the pack's contents, which tells two packs with one
    /// name and version apart.
    digest: [u8; 32],
}

impl ChosenPack {
    /// `pack`, as chosen.
    pub(crate) fn of(pack: &Pack) -> Self {
        let pack = pack.pack_ref();
        Self {
            name: pack.name().to_owned(),
            version: pack.version().to_owned(),
            digest: *pack.digest().as_bytes(),
        }
    }

    /// Whether `pack` is this one: the same name, version and contents.
    pub(crate) fn is(&self, pack: &Pack) -> bool {
        let pack = pack.pack_ref();
        pack.name() == self.name
            && pack.version() == self.version
            && *pack.digest().as_bytes() == self.digest
    }
}

/// What a session was set up with: its packs, in order, and its decider.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SessionChoice {
    /// The packs, in the order chosen; none for a choice of none.
    pub(crate) packs: Vec<ChosenPack>,
    /// The decider its clean-up asks.
    pub(crate) decider: Decider,
    /// The endpoint's address as the settings gave it when the recording
    /// started, for a session that chose the endpoint; `None` if they
    /// named none then.
    pub(crate) endpoint: Option<String>,
}

/// Writes `choice` into `dir`, a session's directory, on `fs`: written
/// under another name, synced, renamed into place and the directory
/// synced, so a crash leaves the whole file or none.
///
/// # Errors
///
/// If any step of the write fails.
pub(crate) fn write<F: Fs>(fs: &F, dir: &Path, choice: &SessionChoice) -> io::Result<()> {
    let partial = dir.join(PARTIAL);
    // A write that failed may have left this name. Its removal is synced
    // first, so a crash can't rename the old partial into place.
    match fs.remove(&partial) {
        Ok(()) => fs.sync_dir(dir)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = fs.create(&partial)?;
    file.write_all(encode(choice).as_bytes())?;
    file.sync()?;
    drop(file);
    fs.rename(&partial, &dir.join(FILE))?;
    fs.sync_dir(dir)
}

/// Removes the choice kept in `dir`, a session's directory, on `fs`, if
/// there is one, and syncs the directory: after a [`write()`] that failed
/// past its rename, so the session reads as having kept none.
///
/// # Errors
///
/// If the file is there and can't be removed, or the directory can't be
/// synced.
pub(crate) fn clear<F: Fs>(fs: &F, dir: &Path) -> io::Result<()> {
    match fs.remove(&dir.join(FILE)) {
        Ok(()) => fs.sync_dir(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The choice kept in `dir`, a session's directory, on `fs`; `Ok(None)` if
/// there's no file.
///
/// # Errors
///
/// If the file is there but can't be read, is longer than any nota writes,
/// or doesn't parse: the session chose something, and clean-up mustn't
/// guess what.
pub(crate) fn read<F: Fs>(fs: &F, dir: &Path) -> Result<Option<SessionChoice>, String> {
    let path = dir.join(FILE);
    let bytes = match fs.read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} can't be read: {e}", path.display())),
    };
    if bytes.len() > MAX_LEN {
        return Err(format!(
            "{} is too big: over {MAX_LEN} bytes",
            path.display()
        ));
    }
    decode(&bytes)
        .map(Some)
        .map_err(|why| format!("{} isn't usable: {why}", path.display()))
}

/// `choice` as the file holds it.
fn encode(choice: &SessionChoice) -> String {
    let mut lines = vec![
        HEADER.to_owned(),
        format!("decider {}", choice.decider.as_str()),
    ];
    if let Some(url) = &choice.endpoint {
        lines.push(format!("endpoint {}", escape(url)));
    }
    for pack in &choice.packs {
        lines.push(format!("pack {}", pack_text(pack)));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// The choice the file's `bytes` hold.
fn decode(bytes: &[u8]) -> Result<SessionChoice, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not text: {e}"))?;
    let mut lines = text.split_terminator('\n');
    match lines.next() {
        Some(HEADER) => {}
        Some(other) => return Err(format!("unknown format {other:?}")),
        None => return Err("empty".to_owned()),
    }
    let mut choice = SessionChoice::default();
    let mut decider_seen = false;
    for line in lines {
        let (name, value) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "decider" if decider_seen => return Err("decider twice".to_owned()),
            "decider" => {
                choice.decider = Decider::parse(value)?;
                decider_seen = true;
            }
            "endpoint" if choice.endpoint.is_some() => return Err("endpoint twice".to_owned()),
            "endpoint" => choice.endpoint = Some(unescape(value)?),
            "pack" if choice.packs.len() == MAX_PACKS => {
                return Err(format!("more than {MAX_PACKS} packs"));
            }
            "pack" => {
                let pack = parse_pack(value)?;
                if choice.packs.iter().any(|p| p.digest == pack.digest) {
                    return Err(format!("pack {} twice", pack.name));
                }
                choice.packs.push(pack);
            }
            _ => {}
        }
    }
    Ok(choice)
}

/// `pack` as a line's value: `<digest> <name> <version>`, the name and
/// version escaped. Setup's remembered choice writes it too.
pub(crate) fn pack_text(pack: &ChosenPack) -> String {
    format!(
        "{} {} {}",
        hex(&pack.digest),
        escape(&pack.name),
        escape(&pack.version)
    )
}

/// The pack a line's `value` names, as [`pack_text`] wrote it.
///
/// # Errors
///
/// What's wrong with it, if it isn't one.
pub(crate) fn parse_pack(value: &str) -> Result<ChosenPack, String> {
    let mut parts = value.split(' ');
    let (Some(digest), Some(name), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("not a pack: {value:?}"));
    };
    Ok(ChosenPack {
        name: unescape(name)?,
        version: unescape(version)?,
        digest: unhex(digest).ok_or_else(|| format!("not a pack digest: {digest:?}"))?,
    })
}

/// `bytes` as lowercase hex digits.
fn hex(bytes: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The 32 bytes `text`'s 64 hex digits give, either case.
fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0; 32];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (byte, pair) in bytes.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(bytes)
}

/// `value` as one space-free field of a line: `\\`, spaces, tabs, line
/// breaks and carriage returns escaped.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ' ' => out.push_str("\\s"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// `value` as [`escape`] wrote it.
fn unescape(value: &str) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('s') => out.push(' '),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            other => return Err(format!("an unknown escape: \\{}", other.unwrap_or(' '))),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
