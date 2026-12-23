//! The engine protocol: how [`ToEngine`] and [`FromEngine`] travel over the
//! engine child's stdin and stdout.
//!
//! Every message is one frame: a little-endian `u32` body length, then the
//! body, a tag byte and the tag's fields. The length is at most
//! [`MAX_BODY_LEN`], so a garbage length can't make the reader allocate
//! gigabytes.
//!
//! | Tag | Direction | Message | Fields after the tag |
//! |---|---|---|---|
//! | `0x00` | both | [`Frame::Hello`] | `b"nota"`, version `u16` |
//! | `0x01` | to engine | [`ToEngine::Audio`] | track `u32`, first sample `u64`, rate `u32`, samples `i16`… |
//! | `0x02` | to engine | [`ToEngine::Flush`] | track `u32` |
//! | `0x03` | to engine | [`ToEngine::Hotwords`] | count `u32`, then each hotword's length in bytes `u16` and its UTF-8 text |
//! | `0x04` | to engine | [`ToEngine::Context`] | as `0x01` |
//! | `0x81` | from engine | [`FromEngine::Transcript`] | track `u32`, start `u64`, end `u64`, word count `u32`, the words, UTF-8 text… |
//! | `0x82` | from engine | [`FromEngine::Confirmed`] | track `u32`, up to `u64` |
//! | `0x83` | from engine | [`FromEngine::LeftOut`] | as `0x03`: count `u32`, then each term's length in bytes `u16` and its UTF-8 text |
//!
//! Each word of a transcript is its first sample `u64`, its end `u64`, its
//! log-probability (the `f32` bits of a [`LogProb`], or
//! [`UNKNOWN_LOG_PROB`] if the engine gave none) `u32`, its text's length
//! in bytes `u32`, then its UTF-8 text. Version 4 had no context, version 3
//! no left-out terms, version 2 no hotwords, version 1 no
//! log-probabilities, and version 0 no word count or words.
//!
//! All integers are little-endian. Each side sends `Hello` first and refuses
//! a peer whose version isn't [`ProtocolVersion::CURRENT`]; the magic bytes
//! make anything that isn't a nota engine fail the handshake rather than
//! pass it by chance. The two directions use separate tags, so a frame sent
//! the wrong way is refused.
//!
//! Bytes from the other process are untrusted: a native crash can leave half
//! a frame, and a library can print to the wrong stream. The decoder checks
//! every field and builds the typed messages ([`AudioChunk`],
//! [`Transcript`], [`HeardWord`], [`SampleRange`], [`LogProb`]) through
//! their checking constructors, so nothing past this module sees raw bytes.
//! Every frame it accepts has exactly one encoding, and the property tests
//! check that.

use std::fmt;
use std::io::{self, Read, Write};

use crate::ids::TrackId;
use crate::log_prob::LogProb;
use crate::messages::{
    AudioChunk, FromEngine, HeardWord, Hotword, MAX_HOTWORDS, ProtocolVersion, ToEngine, Transcript,
};
use crate::time::{SampleIndex, SampleRange, SampleRate};

/// The largest frame body, in bytes: 1 MiB.
pub const MAX_BODY_LEN: usize = 1 << 20;

/// The most samples one [`ToEngine::Audio`] or [`ToEngine::Context`] frame
/// can carry, about 32 s at 16 kHz. Split longer audio into several chunks.
pub const MAX_AUDIO_SAMPLES: usize = (MAX_BODY_LEN - AUDIO_FIXED_LEN) / 2;

/// The longest transcript text one frame can carry, in bytes, with no
/// words. Each word takes [`WORD_FIXED_LEN`] bytes and its text's.
pub const MAX_TEXT_LEN: usize = MAX_BODY_LEN - TRANSCRIPT_FIXED_LEN;

const MAGIC: [u8; 4] = *b"nota";

const TAG_HELLO: u8 = 0x00;
const TAG_AUDIO: u8 = 0x01;
const TAG_FLUSH: u8 = 0x02;
const TAG_HOTWORDS: u8 = 0x03;
const TAG_CONTEXT: u8 = 0x04;
const TAG_TRANSCRIPT: u8 = 0x81;
const TAG_CONFIRMED: u8 = 0x82;
const TAG_LEFT_OUT: u8 = 0x83;

/// Tag, track, first sample, rate; the samples follow.
const AUDIO_FIXED_LEN: usize = 1 + 4 + 8 + 4;
/// Tag, track, start, end, word count; the words and the text follow.
const TRANSCRIPT_FIXED_LEN: usize = 1 + 4 + 8 + 8 + 4;
/// A word's start, end, log-probability and text length; its text
/// follows.
pub const WORD_FIXED_LEN: usize = 8 + 8 + 4 + 4;

/// The log-probability field of a word the engine gave none for: the
/// quiet NaN, which no [`LogProb`] is. Any other NaN is refused, so the
/// field has one encoding for unknown.
pub const UNKNOWN_LOG_PROB: u32 = 0x7fc0_0000;

/// One frame on the wire: the handshake, or a message of type `M`
/// ([`ToEngine`] towards the engine, [`FromEngine`] back).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<M> {
    /// The handshake, sent first by each side.
    Hello(ProtocolVersion),
    /// A message.
    Message(M),
}

/// A message type the protocol carries: [`ToEngine`] or [`FromEngine`].
/// Sealed; the frame layout is this module's business.
pub trait WireMessage: Sized + sealed::Sealed {
    /// Appends the message's tag and fields to `out`.
    #[doc(hidden)]
    fn encode_body(&self, out: &mut Vec<u8>) -> Result<(), EncodeError>;

    /// Parses a body whose first byte, `tag`, isn't the handshake's.
    #[doc(hidden)]
    fn decode_body(tag: u8, fields: &mut Fields<'_>) -> Result<Self, DecodeError>;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for crate::messages::ToEngine {}
    impl Sealed for crate::messages::FromEngine {}
}

impl WireMessage for ToEngine {
    fn encode_body(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        match self {
            Self::Audio(chunk) => encode_audio(TAG_AUDIO, chunk, out)?,
            Self::Flush { track } => {
                out.push(TAG_FLUSH);
                out.extend_from_slice(&track.get().to_le_bytes());
            }
            Self::Hotwords(hotwords) => encode_hotwords(TAG_HOTWORDS, hotwords, out)?,
            Self::Context(chunk) => encode_audio(TAG_CONTEXT, chunk, out)?,
        }
        Ok(())
    }

    fn decode_body(tag: u8, fields: &mut Fields<'_>) -> Result<Self, DecodeError> {
        match tag {
            TAG_AUDIO => decode_audio(fields).map(Self::Audio),
            TAG_FLUSH => {
                let track = TrackId::new(fields.u32()?);
                fields.end()?;
                Ok(Self::Flush { track })
            }
            TAG_HOTWORDS => decode_hotwords(fields).map(Self::Hotwords),
            TAG_CONTEXT => decode_audio(fields).map(Self::Context),
            other => Err(DecodeError::UnknownTag(other)),
        }
    }
}

/// Appends `tag` and `chunk` to `out`: the fields of [`ToEngine::Audio`]
/// and of [`ToEngine::Context`].
///
/// # Errors
///
/// [`EncodeError::TooLarge`] past [`MAX_AUDIO_SAMPLES`].
fn encode_audio(tag: u8, chunk: &AudioChunk, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    if chunk.samples().len() > MAX_AUDIO_SAMPLES {
        return Err(EncodeError::TooLarge);
    }
    out.push(tag);
    out.extend_from_slice(&chunk.track().get().to_le_bytes());
    out.extend_from_slice(&chunk.range().start().get().to_le_bytes());
    out.extend_from_slice(&chunk.rate().hz().to_le_bytes());
    for sample in chunk.samples() {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(())
}

/// The audio in the fields [`encode_audio`] writes after its tag.
///
/// # Errors
///
/// If the rate is out of range, the samples' bytes don't pair up, or the
/// last sample's index would overflow.
fn decode_audio(fields: &mut Fields<'_>) -> Result<AudioChunk, DecodeError> {
    let track = TrackId::new(fields.u32()?);
    let first = SampleIndex::new(fields.u64()?);
    let hz = fields.u32()?;
    let rate = SampleRate::new(hz).ok_or(DecodeError::BadRate(hz))?;
    let (pairs, odd) = fields.rest().as_chunks::<2>();
    if !odd.is_empty() {
        return Err(DecodeError::OddAudioLength);
    }
    let samples = pairs.iter().map(|&pair| i16::from_le_bytes(pair)).collect();
    AudioChunk::new(track, first, rate, samples).ok_or(DecodeError::RangeOverflow)
}

/// Appends `tag` and a list of `hotwords` to `out`: the fields of
/// [`ToEngine::Hotwords`] and of [`FromEngine::LeftOut`].
///
/// # Errors
///
/// [`EncodeError::TooLarge`] past [`MAX_HOTWORDS`]; each hotword is at most
/// [`MAX_HOTWORD_LEN`](crate::messages::MAX_HOTWORD_LEN) bytes, so that
/// many always fit a frame.
fn encode_hotwords(tag: u8, hotwords: &[Hotword], out: &mut Vec<u8>) -> Result<(), EncodeError> {
    let count = u32::try_from(hotwords.len())
        .ok()
        .filter(|_| hotwords.len() <= MAX_HOTWORDS)
        .ok_or(EncodeError::TooLarge)?;
    out.push(tag);
    out.extend_from_slice(&count.to_le_bytes());
    for hotword in hotwords {
        // A hotword is at most MAX_HOTWORD_LEN bytes, so its length fits.
        let len = u16::try_from(hotword.as_str().len()).map_err(|_| EncodeError::TooLarge)?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(hotword.as_str().as_bytes());
    }
    Ok(())
}

/// A list of hotwords' fields, as [`ToEngine::Hotwords`] and
/// [`FromEngine::LeftOut`] carry them: each checked as a [`Hotword`], so
/// the engine never sees text the per-stream format would misread, and
/// the recorder is never told of a term it couldn't have sent.
///
/// # Errors
///
/// [`DecodeError::BadHotword`] for more than [`MAX_HOTWORDS`] or a text
/// that isn't a hotword, [`DecodeError::NotUtf8`], or a short or overlong
/// body.
fn decode_hotwords(fields: &mut Fields<'_>) -> Result<Vec<Hotword>, DecodeError> {
    let count = usize::try_from(fields.u32()?).unwrap_or(usize::MAX);
    if count > MAX_HOTWORDS {
        return Err(DecodeError::BadHotword);
    }
    // Each hotword takes at least three bytes, so a count the body can't
    // hold fails on its first missing field before this grows past it.
    let mut hotwords = Vec::new();
    for _ in 0..count {
        let len = usize::from(fields.u16()?);
        let text = std::str::from_utf8(fields.bytes(len)?).map_err(|_| DecodeError::NotUtf8)?;
        hotwords.push(Hotword::new(text).map_err(|_| DecodeError::BadHotword)?);
    }
    fields.end()?;
    Ok(hotwords)
}

impl WireMessage for FromEngine {
    fn encode_body(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        match self {
            Self::Transcript(transcript) => {
                let words = transcript.words();
                let len = words.iter().fold(
                    TRANSCRIPT_FIXED_LEN.saturating_add(transcript.text().len()),
                    |len, word| {
                        len.saturating_add(WORD_FIXED_LEN)
                            .saturating_add(word.text().len())
                    },
                );
                if len > MAX_BODY_LEN {
                    return Err(EncodeError::TooLarge);
                }
                // Within the body's limit, so these fit a u32.
                let count = u32::try_from(words.len()).map_err(|_| EncodeError::TooLarge)?;
                out.push(TAG_TRANSCRIPT);
                out.extend_from_slice(&transcript.track().get().to_le_bytes());
                out.extend_from_slice(&transcript.range().start().get().to_le_bytes());
                out.extend_from_slice(&transcript.range().end().get().to_le_bytes());
                out.extend_from_slice(&count.to_le_bytes());
                for word in words {
                    let text_len =
                        u32::try_from(word.text().len()).map_err(|_| EncodeError::TooLarge)?;
                    out.extend_from_slice(&word.range().start().get().to_le_bytes());
                    out.extend_from_slice(&word.range().end().get().to_le_bytes());
                    let log_prob = word.log_prob().map_or(UNKNOWN_LOG_PROB, LogProb::to_bits);
                    out.extend_from_slice(&log_prob.to_le_bytes());
                    out.extend_from_slice(&text_len.to_le_bytes());
                    out.extend_from_slice(word.text().as_bytes());
                }
                out.extend_from_slice(transcript.text().as_bytes());
            }
            Self::Confirmed { track, up_to } => {
                out.push(TAG_CONFIRMED);
                out.extend_from_slice(&track.get().to_le_bytes());
                out.extend_from_slice(&up_to.get().to_le_bytes());
            }
            Self::LeftOut(terms) => encode_hotwords(TAG_LEFT_OUT, terms, out)?,
        }
        Ok(())
    }

    fn decode_body(tag: u8, fields: &mut Fields<'_>) -> Result<Self, DecodeError> {
        match tag {
            TAG_TRANSCRIPT => {
                let track = TrackId::new(fields.u32()?);
                let start = SampleIndex::new(fields.u64()?);
                let end = SampleIndex::new(fields.u64()?);
                let range = SampleRange::new(start, end).ok_or(DecodeError::InvertedRange)?;
                let count = fields.u32()?;
                // Grown word by word, not reserved: the count is untrusted,
                // and each word needs bytes the body must hold.
                let mut words = Vec::new();
                for _ in 0..count {
                    let start = SampleIndex::new(fields.u64()?);
                    let end = SampleIndex::new(fields.u64()?);
                    let log_prob = log_prob(fields.u32()?)?;
                    let len = usize::try_from(fields.u32()?).map_err(|_| DecodeError::Short)?;
                    let text = utf8(fields.bytes(len)?)?;
                    let range = SampleRange::new(start, end).ok_or(DecodeError::BadWord)?;
                    let word = HeardWord::new(text, range).ok_or(DecodeError::BadWord)?;
                    words.push(word.with_log_prob(log_prob));
                }
                let text = utf8(fields.rest())?;
                let transcript =
                    Transcript::new(track, range, text).ok_or(DecodeError::EmptyRange)?;
                let transcript = transcript
                    .with_words(words)
                    .map_err(|_| DecodeError::BadWord)?;
                Ok(Self::Transcript(transcript))
            }
            TAG_CONFIRMED => {
                let track = TrackId::new(fields.u32()?);
                let up_to = SampleIndex::new(fields.u64()?);
                fields.end()?;
                Ok(Self::Confirmed { track, up_to })
            }
            TAG_LEFT_OUT => decode_hotwords(fields).map(Self::LeftOut),
            other => Err(DecodeError::UnknownTag(other)),
        }
    }
}

/// A word's log-probability field: `None` for [`UNKNOWN_LOG_PROB`], or the
/// value whose bits it holds.
fn log_prob(bits: u32) -> Result<Option<LogProb>, DecodeError> {
    if bits == UNKNOWN_LOG_PROB {
        return Ok(None);
    }
    LogProb::from_bits(bits)
        .map(Some)
        .ok_or(DecodeError::BadWord)
}

/// `bytes` as text.
fn utf8(bytes: &[u8]) -> Result<String, DecodeError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| DecodeError::NotUtf8)
}

/// The fields of a frame body after its tag, read front to back.
#[derive(Debug)]
pub struct Fields<'a> {
    bytes: &'a [u8],
}

impl<'a> Fields<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (head, tail) = self
            .bytes
            .split_first_chunk::<N>()
            .ok_or(DecodeError::Short)?;
        self.bytes = tail;
        Ok(*head)
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        self.take().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        self.take().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        self.take().map(u64::from_le_bytes)
    }

    /// The next `len` bytes.
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if len > self.bytes.len() {
            return Err(DecodeError::Short);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    /// Everything left.
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }

    /// Fails if anything is left.
    fn end(&self) -> Result<(), DecodeError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

/// Encodes `frame`, length prefix included.
///
/// # Errors
///
/// [`EncodeError::TooLarge`] if the body would pass [`MAX_BODY_LEN`]: audio
/// over [`MAX_AUDIO_SAMPLES`] or text over [`MAX_TEXT_LEN`].
pub fn encode<M: WireMessage>(frame: &Frame<M>) -> Result<Vec<u8>, EncodeError> {
    let mut out = vec![0; 4];
    match frame {
        Frame::Hello(version) => {
            out.push(TAG_HELLO);
            out.extend_from_slice(&MAGIC);
            out.extend_from_slice(&version.get().to_le_bytes());
        }
        Frame::Message(message) => message.encode_body(&mut out)?,
    }
    let body_len = out.len() - 4;
    // The message checks keep the body within the limit; this is the
    // backstop, so the length below always fits.
    let prefix = u32::try_from(body_len)
        .ok()
        .filter(|_| body_len <= MAX_BODY_LEN)
        .ok_or(EncodeError::TooLarge)?;
    out[..4].copy_from_slice(&prefix.to_le_bytes());
    Ok(out)
}

/// Parses one frame body (the bytes after the length prefix).
///
/// # Errors
///
/// A [`DecodeError`] naming the first thing wrong with it.
pub fn decode_body<M: WireMessage>(body: &[u8]) -> Result<Frame<M>, DecodeError> {
    let (&tag, rest) = body.split_first().ok_or(DecodeError::Empty)?;
    let mut fields = Fields { bytes: rest };
    if tag == TAG_HELLO {
        if fields.take::<4>()? != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let version = ProtocolVersion::new(fields.u16()?);
        fields.end()?;
        return Ok(Frame::Hello(version));
    }
    M::decode_body(tag, &mut fields).map(Frame::Message)
}

/// Writes `frame` to `out` in one `write_all` and flushes, so a frame is
/// never left half in a buffer.
///
/// # Errors
///
/// An encoding error (as [`io::ErrorKind::InvalidInput`]) or the writer's.
pub fn write_frame<M: WireMessage>(out: &mut impl Write, frame: &Frame<M>) -> io::Result<()> {
    let bytes = encode(frame).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    out.write_all(&bytes)?;
    out.flush()
}

/// Reads frames from a stream until it ends or a frame is bad.
#[derive(Debug)]
pub struct FrameReader<R> {
    input: R,
    /// Set once a read has failed: the stream's position inside a frame is
    /// then unknown, so nothing more is read from it.
    failed: bool,
}

impl<R: Read> FrameReader<R> {
    /// A reader at the start of `input`, which must be at a frame boundary.
    pub const fn new(input: R) -> Self {
        Self {
            input,
            failed: false,
        }
    }

    /// The next frame, or `Ok(None)` if the stream ended cleanly between
    /// frames.
    ///
    /// # Errors
    ///
    /// A [`ReadError`] if the stream fails, ends inside a frame, or holds a
    /// frame that doesn't parse. After an error every later call fails
    /// with [`ReadError::Failed`]: the reader can't find the next frame
    /// boundary, and a guess could misread audio as text.
    pub fn read_frame<M: WireMessage>(&mut self) -> Result<Option<Frame<M>>, ReadError> {
        if self.failed {
            return Err(ReadError::Failed);
        }
        let result = self.read_inner();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn read_inner<M: WireMessage>(&mut self) -> Result<Option<Frame<M>>, ReadError> {
        let mut prefix = [0_u8; 4];
        let got = read_full(&mut self.input, &mut prefix)?;
        if got == 0 {
            return Ok(None);
        }
        if got < prefix.len() {
            return Err(ReadError::Truncated);
        }
        let len = u32::from_le_bytes(prefix);
        let body_len = usize::try_from(len)
            .ok()
            .filter(|&len| len <= MAX_BODY_LEN)
            .ok_or(ReadError::TooLarge(len))?;
        let mut body = vec![0; body_len];
        if read_full(&mut self.input, &mut body)? < body_len {
            return Err(ReadError::Truncated);
        }
        decode_body(&body).map(Some).map_err(ReadError::Decode)
    }
}

/// Reads until `buf` is full or the input ends, returning how much was read.
fn read_full(input: &mut impl Read, buf: &mut [u8]) -> Result<usize, ReadError> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(ReadError::Io(err)),
        }
    }
    Ok(filled)
}

/// A frame couldn't be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// The body would pass [`MAX_BODY_LEN`].
    TooLarge,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "frame body over {MAX_BODY_LEN} bytes"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// What's wrong with a frame body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The body has no tag.
    Empty,
    /// The tag isn't one this direction carries.
    UnknownTag(u8),
    /// A field runs past the end of the body.
    Short,
    /// Bytes follow the last field of a fixed-size message.
    TrailingBytes,
    /// A handshake without nota's magic bytes.
    BadMagic,
    /// Audio whose sample bytes don't divide into 16-bit samples.
    OddAudioLength,
    /// A sampling rate of zero or above [`SampleRate::MAX_HZ`].
    BadRate(u32),
    /// Audio whose last sample's index would overflow.
    RangeOverflow,
    /// A transcript range that ends before it starts.
    InvertedRange,
    /// A transcript range with no samples in it.
    EmptyRange,
    /// Transcript or word text that isn't UTF-8.
    NotUtf8,
    /// A word with no text, a range that ends before it starts, one
    /// outside its transcript's or overlapping the word before, or a
    /// log-probability field that is neither a [`LogProb`] nor
    /// [`UNKNOWN_LOG_PROB`].
    BadWord,
    /// More than [`MAX_HOTWORDS`] hotwords, or a text that isn't a
    /// [`Hotword`].
    BadHotword,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty frame body"),
            Self::UnknownTag(tag) => write!(f, "unknown tag {tag:#04x}"),
            Self::Short => write!(f, "frame body too short for its fields"),
            Self::TrailingBytes => write!(f, "bytes after the last field"),
            Self::BadMagic => write!(f, "handshake without nota's magic bytes"),
            Self::OddAudioLength => write!(f, "audio bytes not a whole number of samples"),
            Self::BadRate(hz) => write!(f, "sampling rate {hz} Hz out of range"),
            Self::RangeOverflow => write!(f, "audio sample index overflows"),
            Self::InvertedRange => write!(f, "transcript range ends before it starts"),
            Self::EmptyRange => write!(f, "transcript range holds no samples"),
            Self::NotUtf8 => write!(f, "transcript text isn't UTF-8"),
            Self::BadWord => write!(f, "a word without text, or out of its place"),
            Self::BadHotword => write!(f, "too many hotwords, or one the engine can't take"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Why reading a frame failed.
#[derive(Debug)]
pub enum ReadError {
    /// The stream failed.
    Io(io::Error),
    /// The stream ended inside a frame.
    Truncated,
    /// A length prefix over [`MAX_BODY_LEN`].
    TooLarge(u32),
    /// A frame that doesn't parse.
    Decode(DecodeError),
    /// An earlier read failed, so the stream can't be read any further.
    Failed,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "engine stream failed: {err}"),
            Self::Truncated => write!(f, "engine stream ended inside a frame"),
            Self::TooLarge(len) => write!(f, "frame length {len} over {MAX_BODY_LEN}"),
            Self::Decode(err) => write!(f, "bad frame: {err}"),
            Self::Failed => write!(f, "engine stream already failed"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Decode(err) => Some(err),
            Self::Truncated | Self::TooLarge(_) | Self::Failed => None,
        }
    }
}

#[cfg(test)]
mod props;

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(first: u64, samples: Vec<i16>) -> AudioChunk {
        AudioChunk::new(
            TrackId::new(7),
            SampleIndex::new(first),
            SampleRate::SPEECH,
            samples,
        )
        .unwrap()
    }

    #[test]
    fn hello_layout() {
        let bytes = encode::<ToEngine>(&Frame::Hello(ProtocolVersion::CURRENT)).unwrap();
        assert_eq!(bytes, [7, 0, 0, 0, 0x00, b'n', b'o', b't', b'a', 5, 0]);
    }

    /// A context frame is an audio frame under its own tag, and reads back
    /// as context.
    #[test]
    fn context_layout() {
        let audio = encode(&Frame::Message(ToEngine::Audio(chunk(0x0102, vec![1, -2])))).unwrap();
        let frame = Frame::Message(ToEngine::Context(chunk(0x0102, vec![1, -2])));
        let bytes = encode(&frame).unwrap();
        let mut want = audio;
        want[4] = 0x04;
        assert_eq!(bytes, want);
        assert_eq!(decode_body::<ToEngine>(&bytes[4..]), Ok(frame));
    }

    /// A hotwords frame is its count, then each hotword's length and text,
    /// and reads back to the same hotwords.
    #[test]
    fn hotwords_layout() {
        let hotwords = ["amlodipine", "varicose veins"].map(|t| Hotword::new(t).unwrap());
        let frame = Frame::Message(ToEngine::Hotwords(hotwords.to_vec()));
        let bytes = encode(&frame).unwrap();
        let mut want = vec![33, 0, 0, 0, 0x03, 2, 0, 0, 0, 10, 0];
        want.extend_from_slice(b"amlodipine");
        want.extend_from_slice(&[14, 0]);
        want.extend_from_slice(b"varicose veins");
        assert_eq!(bytes, want);
        assert_eq!(decode_body::<ToEngine>(&bytes[4..]), Ok(frame));
    }

    /// A hotwords frame is refused for each way it could be wrong: a text
    /// the per-stream format would misread, too many, bytes that aren't
    /// UTF-8, a count the body doesn't hold, or bytes after the last.
    #[test]
    fn bad_hotwords_are_refused() {
        let body = |count: u32, texts: &[&[u8]]| {
            let mut body = vec![TAG_HOTWORDS];
            body.extend_from_slice(&count.to_le_bytes());
            for text in texts {
                body.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
                body.extend_from_slice(text);
            }
            body
        };
        let refused = |bytes: &[u8]| decode_body::<ToEngine>(bytes).unwrap_err();
        assert_eq!(refused(&body(1, &[b"mmol/L"])), DecodeError::BadHotword);
        assert_eq!(refused(&body(1, &[b"a\0b"])), DecodeError::BadHotword);
        assert_eq!(refused(&body(1, &[b"dose :3"])), DecodeError::BadHotword);
        assert_eq!(refused(&body(1, &[b""])), DecodeError::BadHotword);
        let over = u32::try_from(MAX_HOTWORDS + 1).unwrap();
        assert_eq!(refused(&body(over, &[])), DecodeError::BadHotword);
        assert_eq!(refused(&body(1, &[b"\xff"])), DecodeError::NotUtf8);
        assert_eq!(refused(&body(2, &[b"amlodipine"])), DecodeError::Short);
        let mut trailing = body(1, &[b"amlodipine"]);
        trailing.push(0);
        assert_eq!(refused(&trailing), DecodeError::TrailingBytes);
        let too_many = vec![Hotword::new("a").unwrap(); MAX_HOTWORDS + 1];
        assert_eq!(
            encode(&Frame::Message(ToEngine::Hotwords(too_many))),
            Err(EncodeError::TooLarge)
        );
    }

    /// A hotwords frame with exactly [`MAX_HOTWORDS`] hotwords is sent and
    /// read back; one more is refused (in `bad_hotwords_are_refused`).
    #[test]
    fn hotwords_at_the_limit_read_back() {
        let hotwords = vec![Hotword::new("a").unwrap(); MAX_HOTWORDS];
        let frame = Frame::Message(ToEngine::Hotwords(hotwords));
        let bytes = encode(&frame).unwrap();
        assert_eq!(decode_body::<ToEngine>(&bytes[4..]), Ok(frame));
    }

    /// A left-out frame is laid out as a hotwords frame under its own tag,
    /// and reads back to the same terms, only from the engine.
    #[test]
    fn left_out_layout() {
        let terms = ["amlodipine", "varicose veins"].map(|t| Hotword::new(t).unwrap());
        let frame = Frame::Message(FromEngine::LeftOut(terms.to_vec()));
        let bytes = encode(&frame).unwrap();
        let mut want = vec![33, 0, 0, 0, 0x83, 2, 0, 0, 0, 10, 0];
        want.extend_from_slice(b"amlodipine");
        want.extend_from_slice(&[14, 0]);
        want.extend_from_slice(b"varicose veins");
        assert_eq!(bytes, want);
        assert_eq!(decode_body::<FromEngine>(&bytes[4..]), Ok(frame));
        // Sent the wrong way, it's refused rather than misread.
        assert_eq!(
            decode_body::<ToEngine>(&bytes[4..]),
            Err(DecodeError::UnknownTag(0x83))
        );
    }

    /// A left-out frame is refused as a hotwords frame is: a text that
    /// isn't a hotword, too many, or bytes after the last.
    #[test]
    fn bad_left_out_terms_are_refused() {
        let body = |count: u32, texts: &[&[u8]]| {
            let mut body = vec![TAG_LEFT_OUT];
            body.extend_from_slice(&count.to_le_bytes());
            for text in texts {
                body.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
                body.extend_from_slice(text);
            }
            body
        };
        let refused = |bytes: &[u8]| decode_body::<FromEngine>(bytes).unwrap_err();
        assert_eq!(refused(&body(1, &[b"mmol/L"])), DecodeError::BadHotword);
        let over = u32::try_from(MAX_HOTWORDS + 1).unwrap();
        assert_eq!(refused(&body(over, &[])), DecodeError::BadHotword);
        let mut trailing = body(1, &[b"amlodipine"]);
        trailing.push(0);
        assert_eq!(refused(&trailing), DecodeError::TrailingBytes);
        let too_many = vec![Hotword::new("a").unwrap(); MAX_HOTWORDS + 1];
        assert_eq!(
            encode(&Frame::Message(FromEngine::LeftOut(too_many))),
            Err(EncodeError::TooLarge)
        );
    }

    /// [`MAX_HOTWORDS`] terms, each the longest a hotword can be, still fit
    /// one left-out frame, so an engine can always say what it left out.
    #[test]
    fn the_most_left_out_terms_fit_a_frame() {
        let longest = Hotword::new(&"a".repeat(crate::messages::MAX_HOTWORD_LEN)).unwrap();
        let frame = Frame::Message(FromEngine::LeftOut(vec![longest; MAX_HOTWORDS]));
        let bytes = encode(&frame).unwrap();
        assert!(bytes.len() - 4 <= MAX_BODY_LEN, "{}", bytes.len());
        assert_eq!(decode_body::<FromEngine>(&bytes[4..]), Ok(frame));
    }

    #[test]
    fn audio_layout() {
        let frame = Frame::Message(ToEngine::Audio(chunk(0x0102, vec![1, -2])));
        let bytes = encode(&frame).unwrap();
        let mut want = vec![21, 0, 0, 0, 0x01, 7, 0, 0, 0];
        want.extend_from_slice(&0x0102_u64.to_le_bytes());
        want.extend_from_slice(&16_000_u32.to_le_bytes());
        want.extend_from_slice(&[1, 0, 0xfe, 0xff]);
        assert_eq!(bytes, want);
        assert_eq!(decode_body::<ToEngine>(&bytes[4..]), Ok(frame));
    }

    fn range(a: u64, b: u64) -> SampleRange {
        SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap()
    }

    #[test]
    fn transcript_layout() {
        let word = |text: &str, a, b| HeardWord::new(text.to_owned(), range(a, b)).unwrap();
        // One word with a log-probability, one without.
        let unsure = word("hé", 10, 14).with_log_prob(LogProb::new(-0.5));
        let transcript = Transcript::new(TrackId::new(1), range(10, 30), "hé there".into())
            .unwrap()
            .with_words(vec![unsure, word("there", 15, 30)])
            .unwrap();
        let frame = Frame::Message(FromEngine::Transcript(transcript));
        let bytes = encode(&frame).unwrap();
        let mut want = vec![0x81, 1, 0, 0, 0];
        want.extend_from_slice(&10_u64.to_le_bytes());
        want.extend_from_slice(&30_u64.to_le_bytes());
        want.extend_from_slice(&2_u32.to_le_bytes());
        want.extend_from_slice(&10_u64.to_le_bytes());
        want.extend_from_slice(&14_u64.to_le_bytes());
        want.extend_from_slice(&(-0.5_f32).to_bits().to_le_bytes());
        want.extend_from_slice(&3_u32.to_le_bytes());
        want.extend_from_slice("hé".as_bytes());
        want.extend_from_slice(&15_u64.to_le_bytes());
        want.extend_from_slice(&30_u64.to_le_bytes());
        want.extend_from_slice(&[0x00, 0x00, 0xc0, 0x7f]);
        want.extend_from_slice(&5_u32.to_le_bytes());
        want.extend_from_slice(b"there");
        want.extend_from_slice("hé there".as_bytes());
        assert_eq!(
            &bytes[..4],
            &u32::try_from(want.len()).unwrap().to_le_bytes()
        );
        assert_eq!(&bytes[4..], want.as_slice());
        assert_eq!(decode_body::<FromEngine>(&bytes[4..]), Ok(frame));
    }

    /// A transcript body over `0..20` with `words` (start, end, text bytes),
    /// each with no log-probability, and the text "x".
    fn transcript_body(count: u32, words: &[(u64, u64, &[u8])]) -> Vec<u8> {
        let words: Vec<_> = words
            .iter()
            .map(|&(start, end, text)| (start, end, UNKNOWN_LOG_PROB, text))
            .collect();
        transcript_body_with(count, &words)
    }

    /// [`transcript_body`] with each word's log-probability field given.
    fn transcript_body_with(count: u32, words: &[(u64, u64, u32, &[u8])]) -> Vec<u8> {
        let mut body = vec![0x81, 0, 0, 0, 0];
        body.extend_from_slice(&0_u64.to_le_bytes());
        body.extend_from_slice(&20_u64.to_le_bytes());
        body.extend_from_slice(&count.to_le_bytes());
        for &(start, end, log_prob, text) in words {
            body.extend_from_slice(&start.to_le_bytes());
            body.extend_from_slice(&end.to_le_bytes());
            body.extend_from_slice(&log_prob.to_le_bytes());
            body.extend_from_slice(&u32::try_from(text.len()).unwrap().to_le_bytes());
            body.extend_from_slice(text);
        }
        body.push(b'x');
        body
    }

    #[test]
    fn bad_words_are_refused() {
        let decode = |body: Vec<u8>| decode_body::<FromEngine>(&body);
        assert!(decode(transcript_body(2, &[(0, 5, b"a"), (5, 20, b"b")])).is_ok());
        // Inverted, empty text, outside, overlapping, out of order.
        for words in [
            [(5, 4, &b"a"[..])].as_slice(),
            &[(0, 5, b"")],
            &[(0, 21, b"a")],
            &[(0, 6, b"a"), (5, 9, b"b")],
            &[(9, 10, b"a"), (0, 1, b"b")],
        ] {
            let count = u32::try_from(words.len()).unwrap();
            assert_eq!(
                decode(transcript_body(count, words)),
                Err(DecodeError::BadWord),
                "{words:?}"
            );
        }
        assert_eq!(
            decode(transcript_body(1, &[(0, 5, &[0xff])])),
            Err(DecodeError::NotUtf8)
        );
        // A count the body can't hold, and a word's text running past the
        // end: neither is read past the body.
        assert_eq!(
            decode(transcript_body(u32::MAX, &[(0, 5, b"a")])),
            Err(DecodeError::Short)
        );
        let mut long = transcript_body(1, &[(0, 5, b"a")]);
        let at = 1 + 4 + 8 + 8 + 4 + 8 + 8 + 4;
        long[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(long), Err(DecodeError::Short));
        // A version-0 transcript, with no word count, isn't misread as one.
        let mut old = vec![0x81, 0, 0, 0, 0];
        old.extend_from_slice(&0_u64.to_le_bytes());
        old.extend_from_slice(&20_u64.to_le_bytes());
        old.extend_from_slice(b"hi");
        assert_eq!(decode(old), Err(DecodeError::Short));
    }

    /// A word's log-probability field reads back as the value or as
    /// unknown, and anything else in it is refused: so each word has one
    /// encoding, and a garbage field isn't taken for a score.
    #[test]
    fn a_log_prob_field_is_a_value_or_unknown() {
        let decode = |bits: u32| {
            let body = transcript_body_with(1, &[(0, 5, bits, b"a")]);
            match decode_body::<FromEngine>(&body) {
                Ok(Frame::Message(FromEngine::Transcript(t))) => Ok(t.words()[0].log_prob()),
                Ok(other) => panic!("{other:?}"),
                Err(err) => Err(err),
            }
        };
        assert_eq!(decode(UNKNOWN_LOG_PROB), Ok(None));
        assert_eq!(decode((-0.75_f32).to_bits()), Ok(LogProb::new(-0.75)));
        assert_eq!(decode(0), Ok(Some(LogProb::CERTAIN)));
        // Above zero, a negative zero, infinities, and NaNs but the one.
        for bad in [
            0.5_f32.to_bits(),
            (-0.0_f32).to_bits(),
            f32::INFINITY.to_bits(),
            f32::NEG_INFINITY.to_bits(),
            0xffc0_0000,
            0x7fc0_0001,
            0x7f80_0001,
        ] {
            assert_eq!(decode(bad), Err(DecodeError::BadWord), "{bad:#010x}");
        }
    }

    /// A version-1 word, with no log-probability field, isn't misread as
    /// a version-2 one: its text length lands in the log-probability's
    /// place and its text in the length's.
    #[test]
    fn a_version_one_word_is_not_misread() {
        let mut old = vec![0x81, 0, 0, 0, 0];
        old.extend_from_slice(&0_u64.to_le_bytes());
        old.extend_from_slice(&20_u64.to_le_bytes());
        old.extend_from_slice(&1_u32.to_le_bytes());
        old.extend_from_slice(&0_u64.to_le_bytes());
        old.extend_from_slice(&5_u64.to_le_bytes());
        old.extend_from_slice(&4_u32.to_le_bytes());
        old.extend_from_slice(b"word");
        old.extend_from_slice(b"word");
        // The length 4 reads as a log-probability's bits: a tiny positive
        // number, so not one.
        assert_eq!(decode_body::<FromEngine>(&old), Err(DecodeError::BadWord));
    }

    #[test]
    fn confirmed_layout() {
        let frame = Frame::Message(FromEngine::Confirmed {
            track: TrackId::new(1),
            up_to: SampleIndex::new(300),
        });
        let bytes = encode(&frame).unwrap();
        assert_eq!(
            bytes,
            [13, 0, 0, 0, 0x82, 1, 0, 0, 0, 0x2c, 1, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn a_frame_sent_the_wrong_way_is_refused() {
        let flush = encode(&Frame::Message(ToEngine::Flush {
            track: TrackId::new(0),
        }))
        .unwrap();
        assert_eq!(
            decode_body::<FromEngine>(&flush[4..]),
            Err(DecodeError::UnknownTag(TAG_FLUSH))
        );
    }

    #[test]
    fn bad_handshakes() {
        assert_eq!(
            decode_body::<ToEngine>(&[0x00, b'n', b'o', b't', b'e', 0, 0]),
            Err(DecodeError::BadMagic)
        );
        assert_eq!(
            decode_body::<ToEngine>(&[0x00, b'n', b'o', b't', b'a', 0]),
            Err(DecodeError::Short)
        );
        assert_eq!(
            decode_body::<ToEngine>(&[0x00, b'n', b'o', b't', b'a', 0, 0, 9]),
            Err(DecodeError::TrailingBytes)
        );
        assert_eq!(
            decode_body::<FromEngine>(&[0x00, b'n', b'o', b't', b'a', 3, 1]),
            Ok(Frame::Hello(ProtocolVersion::new(0x0103)))
        );
    }

    #[test]
    fn bad_fields() {
        assert_eq!(decode_body::<ToEngine>(&[]), Err(DecodeError::Empty));
        // Audio at a zero rate, and with an odd byte.
        let mut audio = vec![0x01, 0, 0, 0, 0];
        audio.extend_from_slice(&0_u64.to_le_bytes());
        let mut zero_rate = audio.clone();
        zero_rate.extend_from_slice(&0_u32.to_le_bytes());
        assert_eq!(
            decode_body::<ToEngine>(&zero_rate),
            Err(DecodeError::BadRate(0))
        );
        audio.extend_from_slice(&16_000_u32.to_le_bytes());
        audio.push(1);
        assert_eq!(
            decode_body::<ToEngine>(&audio),
            Err(DecodeError::OddAudioLength)
        );
        // Audio whose end overflows.
        let mut overflow = vec![0x01, 0, 0, 0, 0];
        overflow.extend_from_slice(&u64::MAX.to_le_bytes());
        overflow.extend_from_slice(&16_000_u32.to_le_bytes());
        overflow.extend_from_slice(&[0, 0]);
        assert_eq!(
            decode_body::<ToEngine>(&overflow),
            Err(DecodeError::RangeOverflow)
        );
        // A transcript that ends before it starts, and one that isn't text.
        let mut transcript = vec![0x81, 0, 0, 0, 0];
        transcript.extend_from_slice(&5_u64.to_le_bytes());
        transcript.extend_from_slice(&4_u64.to_le_bytes());
        transcript.extend_from_slice(&0_u32.to_le_bytes());
        assert_eq!(
            decode_body::<FromEngine>(&transcript),
            Err(DecodeError::InvertedRange)
        );
        // One that covers no samples, even with text.
        let mut empty = vec![0x81, 0, 0, 0, 0];
        empty.extend_from_slice(&4_u64.to_le_bytes());
        empty.extend_from_slice(&4_u64.to_le_bytes());
        empty.extend_from_slice(&0_u32.to_le_bytes());
        empty.extend_from_slice(b"hi");
        assert_eq!(
            decode_body::<FromEngine>(&empty),
            Err(DecodeError::EmptyRange)
        );
        assert_eq!(
            DecodeError::EmptyRange.to_string(),
            "transcript range holds no samples"
        );
        let mut not_text = vec![0x81, 0, 0, 0, 0];
        not_text.extend_from_slice(&4_u64.to_le_bytes());
        not_text.extend_from_slice(&5_u64.to_le_bytes());
        not_text.extend_from_slice(&0_u32.to_le_bytes());
        not_text.push(0xff);
        assert_eq!(
            decode_body::<FromEngine>(&not_text),
            Err(DecodeError::NotUtf8)
        );
    }

    #[test]
    fn too_large_to_encode() {
        let audio = chunk(0, vec![0; MAX_AUDIO_SAMPLES + 1]);
        assert_eq!(
            encode(&Frame::Message(ToEngine::Audio(audio))),
            Err(EncodeError::TooLarge)
        );
        let fits = chunk(0, vec![0; MAX_AUDIO_SAMPLES]);
        let bytes = encode(&Frame::Message(ToEngine::Audio(fits))).unwrap();
        assert!(bytes.len() - 4 <= MAX_BODY_LEN);
        let text = Transcript::new(
            TrackId::new(0),
            SampleRange::new(SampleIndex::ZERO, SampleIndex::new(1)).unwrap(),
            "x".repeat(MAX_TEXT_LEN + 1),
        )
        .unwrap();
        assert_eq!(
            encode(&Frame::Message(FromEngine::Transcript(text))),
            Err(EncodeError::TooLarge)
        );
        // Text that fits alone, but not with its word.
        let word = HeardWord::new("x".into(), range(0, 1)).unwrap();
        let text = Transcript::new(TrackId::new(0), range(0, 1), "x".repeat(MAX_TEXT_LEN))
            .unwrap()
            .with_words(vec![word])
            .unwrap();
        assert_eq!(
            encode(&Frame::Message(FromEngine::Transcript(text))),
            Err(EncodeError::TooLarge)
        );
    }

    #[test]
    fn limits_fill_a_frame_exactly() {
        assert_eq!(MAX_AUDIO_SAMPLES, 524_279);
        assert_eq!(MAX_TEXT_LEN, MAX_BODY_LEN - 25);
        assert_eq!(WORD_FIXED_LEN, 24);
        // The longest text fills the body to the byte; audio to within one
        // (an odd byte can't hold a sample).
        let text = Transcript::new(
            TrackId::new(0),
            SampleRange::new(SampleIndex::ZERO, SampleIndex::new(1)).unwrap(),
            "x".repeat(MAX_TEXT_LEN),
        )
        .unwrap();
        let bytes = encode(&Frame::Message(FromEngine::Transcript(text.clone()))).unwrap();
        assert_eq!(bytes.len() - 4, MAX_BODY_LEN);
        assert_eq!(
            decode_body::<FromEngine>(&bytes[4..]),
            Ok(Frame::Message(FromEngine::Transcript(text)))
        );
        let audio = chunk(0, vec![1; MAX_AUDIO_SAMPLES]);
        let bytes = encode(&Frame::Message(ToEngine::Audio(audio))).unwrap();
        assert_eq!(bytes.len() - 4, MAX_BODY_LEN - 1);
        let mut reader = FrameReader::new(&bytes[..]);
        assert!(reader.read_frame::<ToEngine>().unwrap().is_some());
    }

    /// A reader that plays a script of reads, then reports the end of the
    /// stream. It counts every read, so a test can tell an error that was
    /// read again from one that was returned at once; and since it ends
    /// rather than failing for ever, retrying an error ends the read
    /// instead of spinning.
    struct Script {
        /// The reads still to come: bytes to hand over, or an error.
        steps: std::collections::VecDeque<Result<Vec<u8>, io::ErrorKind>>,
        /// How many times the stream has been read.
        reads: usize,
    }

    impl Script {
        /// A stream that plays `steps` in order, not yet read.
        fn new(steps: impl IntoIterator<Item = Result<Vec<u8>, io::ErrorKind>>) -> Self {
            Self {
                steps: steps.into_iter().collect(),
                reads: 0,
            }
        }
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            match self.steps.pop_front() {
                None => Ok(0),
                Some(Err(kind)) => Err(io::Error::from(kind)),
                Some(Ok(mut bytes)) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    let rest = bytes.split_off(n);
                    if !rest.is_empty() {
                        self.steps.push_front(Ok(rest));
                    }
                    Ok(n)
                }
            }
        }
    }

    /// An interruption is read past, and the failure after it ends the
    /// frame as an error, from the second read.
    #[test]
    fn a_failing_stream_is_an_error_but_an_interruption_is_retried() {
        let mut stream = Script::new([
            Err(io::ErrorKind::Interrupted),
            Err(io::ErrorKind::BrokenPipe),
        ]);
        let mut reader = FrameReader::new(&mut stream);
        match reader.read_frame::<FromEngine>() {
            Err(ReadError::Io(err)) => assert_eq!(err.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("{other:?}"),
        }
        assert_eq!(stream.reads, 2);
    }

    /// An error other than an interruption is handed back from the read
    /// that failed, without reading again.
    #[test]
    fn read_full_returns_a_failure_without_reading_again() {
        for kind in [
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Other,
        ] {
            let mut stream = Script::new([Err(kind), Ok(vec![1, 2, 3, 4])]);
            let mut buf = [0_u8; 4];
            match read_full(&mut stream, &mut buf) {
                Err(ReadError::Io(err)) => assert_eq!(err.kind(), kind),
                other => panic!("{kind:?}: {other:?}"),
            }
            assert_eq!(stream.reads, 1, "{kind:?}");
            assert_eq!(buf, [0; 4], "{kind:?}");
        }
    }

    /// A read cut short by an interruption is read again, and the bytes on
    /// either side of it make up the whole buffer.
    #[test]
    fn read_full_reads_again_after_an_interruption() {
        let mut stream = Script::new([
            Err(io::ErrorKind::Interrupted),
            Ok(vec![1]),
            Err(io::ErrorKind::Interrupted),
            Err(io::ErrorKind::Interrupted),
            Ok(vec![2, 3, 4, 5]),
        ]);
        let mut buf = [0_u8; 4];
        assert_eq!(read_full(&mut stream, &mut buf).unwrap(), 4);
        assert_eq!(buf, [1, 2, 3, 4]);
        // Full after the fifth read, so it doesn't read again for the byte
        // left over.
        assert_eq!(stream.reads, 5);
    }

    /// A frame whose prefix and body are both interrupted is read whole.
    #[test]
    fn an_interrupted_frame_is_read_whole() {
        let frame = Frame::Message(FromEngine::Confirmed {
            track: TrackId::new(2),
            up_to: SampleIndex::new(48_000),
        });
        let bytes = encode(&frame).unwrap();
        let mut stream = Script::new([
            Err(io::ErrorKind::Interrupted),
            Ok(bytes[..2].to_vec()),
            Err(io::ErrorKind::Interrupted),
            Ok(bytes[2..6].to_vec()),
            Err(io::ErrorKind::Interrupted),
            Ok(bytes[6..].to_vec()),
        ]);
        let mut reader = FrameReader::new(&mut stream);
        assert_eq!(reader.read_frame::<FromEngine>().unwrap(), Some(frame));
        assert!(reader.read_frame::<FromEngine>().unwrap().is_none());
    }

    #[test]
    fn errors_say_what_went_wrong() {
        use std::error::Error as _;
        assert_eq!(
            EncodeError::TooLarge.to_string(),
            "frame body over 1048576 bytes"
        );
        assert_eq!(
            DecodeError::UnknownTag(0x42).to_string(),
            "unknown tag 0x42"
        );
        assert_eq!(
            DecodeError::BadRate(0).to_string(),
            "sampling rate 0 Hz out of range"
        );
        for err in [
            DecodeError::Empty,
            DecodeError::Short,
            DecodeError::TrailingBytes,
            DecodeError::BadMagic,
            DecodeError::OddAudioLength,
            DecodeError::RangeOverflow,
            DecodeError::InvertedRange,
            DecodeError::EmptyRange,
            DecodeError::NotUtf8,
            DecodeError::BadWord,
        ] {
            assert!(!err.to_string().is_empty());
        }
        let decode = ReadError::Decode(DecodeError::NotUtf8);
        assert_eq!(decode.to_string(), "bad frame: transcript text isn't UTF-8");
        assert!(decode.source().is_some());
        let io = ReadError::Io(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(io.to_string().starts_with("engine stream failed"));
        assert!(io.source().is_some());
        assert_eq!(
            ReadError::TooLarge(9).to_string(),
            "frame length 9 over 1048576"
        );
        assert!(ReadError::Truncated.source().is_none());
        assert!(!ReadError::Truncated.to_string().is_empty());
        assert!(!ReadError::Failed.to_string().is_empty());
    }

    #[test]
    fn reader_refuses_a_huge_length_without_allocating_it() {
        let bytes = u32::MAX.to_le_bytes();
        let mut reader = FrameReader::new(&bytes[..]);
        assert!(matches!(
            reader.read_frame::<FromEngine>(),
            Err(ReadError::TooLarge(u32::MAX))
        ));
        assert!(matches!(
            reader.read_frame::<FromEngine>(),
            Err(ReadError::Failed)
        ));
    }

    #[test]
    fn reader_ends_cleanly_only_between_frames() {
        let bytes = encode::<FromEngine>(&Frame::Hello(ProtocolVersion::CURRENT)).unwrap();
        let mut reader = FrameReader::new(&bytes[..]);
        assert_eq!(
            reader.read_frame::<FromEngine>().unwrap(),
            Some(Frame::Hello(ProtocolVersion::CURRENT))
        );
        assert!(reader.read_frame::<FromEngine>().unwrap().is_none());

        for cut in 1..bytes.len() {
            let mut reader = FrameReader::new(&bytes[..cut]);
            assert!(
                matches!(reader.read_frame::<FromEngine>(), Err(ReadError::Truncated)),
                "cut at {cut}"
            );
        }
    }

    /// A stream cut inside a length prefix ends truncated, even when the
    /// bytes that came would read as a zero length.
    #[test]
    fn a_cut_prefix_is_truncated_even_if_it_reads_as_zero() {
        // The first byte of a 256-byte body's prefix, `[0, 1, 0, 0]`: zero,
        // like the three that never came. Read as a whole prefix, it would
        // be an empty frame, refused as a bad body rather than a cut one.
        let bytes = [0_u8];
        let mut reader = FrameReader::new(&bytes[..]);
        assert!(matches!(
            reader.read_frame::<FromEngine>(),
            Err(ReadError::Truncated)
        ));
    }

    /// A frame is handed over once its last byte has come, without asking
    /// the stream for more: a stream that breaks right after a frame still
    /// gives that frame.
    #[test]
    fn a_whole_frame_is_read_without_asking_the_stream_for_more() {
        let frame = Frame::Message(FromEngine::Confirmed {
            track: TrackId::new(1),
            up_to: SampleIndex::new(300),
        });
        let bytes = encode(&frame).unwrap();
        // The bytes, then a broken pipe on the read after the last of them.
        let stream = Script::new([Ok(bytes), Err(io::ErrorKind::BrokenPipe)]);
        let mut reader = FrameReader::new(stream);
        assert_eq!(reader.read_frame::<FromEngine>().unwrap(), Some(frame));
        // The next read reaches the break.
        match reader.read_frame::<FromEngine>() {
            Err(ReadError::Io(err)) => assert_eq!(err.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn write_frame_writes_the_encoding() {
        let frame = Frame::Message(ToEngine::Flush {
            track: TrackId::new(2),
        });
        let mut out = Vec::new();
        write_frame(&mut out, &frame).unwrap();
        assert_eq!(out, encode(&frame).unwrap());

        let too_big = Frame::Message(ToEngine::Audio(chunk(0, vec![0; MAX_AUDIO_SAMPLES + 1])));
        let err = write_frame(&mut Vec::new(), &too_big).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
