//! What each audio endpoint takes.
//!
//! Two endpoints, two vocabularies: speech is a voice, a container and a speed, and a transcription
//! is a language hint and a timestamp granularity. They share a path prefix and nothing else, which
//! is why they are two types rather than one with a field that is meaningless on the other half.
//! `docs/plans/03-openai-dtos.md` §4 and §5 are the wire lists these were transcribed from.

use crate::inference::ProviderOptions;

/// What to send with `POST /audio/speech`.
///
/// Built with [`AudioSpeechOptions::new`], because the one argument this wire cannot default is the
/// voice: a driver that picked one would be choosing whose voice the caller's words arrive in.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSpeechOptions {
    /// Which voice reads the text.
    pub voice: Voice,
    /// The container the clip comes back in, which decides the media type of the part.
    ///
    /// Unset sends nothing, and the wire's own default is `mp3`.
    pub response_format: Option<AudioResponseFormat>,
    /// How fast to read it, `0.25..=4.0`.
    pub speed: Option<f32>,
    /// How the words should sound: a delivery direction, not a persona.
    ///
    /// This is the wire's `instructions` field, which styles a reading. It is not a system prompt:
    /// a caller who puts a persona here is asking for something this field does not do, and the
    /// newer voices are the only ones that honour it at all.
    pub instructions: Option<String>,
}

impl AudioSpeechOptions {
    /// A speech call with the argument the wire requires.
    #[must_use]
    pub fn new(voice: Voice) -> Self {
        Self {
            voice,
            response_format: None,
            speed: None,
            instructions: None,
        }
    }
}

impl ProviderOptions for AudioSpeechOptions {
    const ID: &'static str = "openai/audio-speech";
}

/// Which voice reads a sentence.
///
/// A closed list for the voices this wire names, plus [`Voice::Custom`] for an id a deployment
/// publishes itself, so a misspelling is a compile error rather than a paid round trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Voice {
    /// The provider's first named voice.
    Alloy,
    /// Low and breathy.
    Ash,
    /// Even and measured.
    Ballad,
    /// Bright.
    Coral,
    /// Neutral.
    Echo,
    /// British and clipped.
    Fable,
    /// Deep.
    Onyx,
    /// The provider's most usual default in its own examples.
    Nova,
    /// Calm.
    Sage,
    /// Light.
    Shimmer,
    /// Warm.
    Verse,
    /// The shared voice list names it; the endpoint's own legacy names do not.
    Marin,
    /// The shared voice list names it; the endpoint's own legacy names do not.
    Cedar,
    /// A voice id this list does not name, sent as `{"id": "..."}`.
    Custom(String),
}

#[cfg(test)]
impl Voice {
    /// Every built-in voice, so a test can iterate the list instead of repeating part of it.
    pub(crate) const fn all() -> &'static [Self] {
        &[
            Self::Alloy,
            Self::Ash,
            Self::Ballad,
            Self::Coral,
            Self::Echo,
            Self::Fable,
            Self::Onyx,
            Self::Nova,
            Self::Sage,
            Self::Shimmer,
            Self::Verse,
            Self::Marin,
            Self::Cedar,
        ]
    }
}

/// The container a synthesized clip comes back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioResponseFormat {
    /// `audio/mpeg`.
    Mp3,
    /// `audio/ogg`: an Ogg container holding Opus.
    Opus,
    /// `audio/aac`.
    Aac,
    /// `audio/flac`.
    Flac,
    /// `audio/wav`.
    Wav,
    /// Raw 16-bit samples with no container, `audio/L16`.
    Pcm,
}

impl AudioResponseFormat {
    /// The media type the bytes are, given the container that was asked for.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
            Self::Aac => "audio/aac",
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
            Self::Pcm => "audio/L16",
        }
    }

    /// The wire word.
    pub(crate) const fn wire(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Aac => "aac",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Pcm => "pcm",
        }
    }
}

/// What to send with `POST /audio/transcriptions`.
///
/// The recording itself is not here: it is the message's single [`Part::Audio`][audio], because a
/// transcript is one recording and the message already carries media. Everything below is a knob.
///
/// [audio]: crate::message::Part::Audio
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioTranscriptionOptions {
    /// The language spoken, as an ISO-639-1 code, when the caller already knows it.
    pub language: Option<String>,
    /// Several candidate languages, for a recording that may be in any of them.
    pub languages: Vec<String>,
    /// Words and names the model should prefer: a spelling hint for the transcript, not an
    /// instruction to the model.
    pub keywords: Vec<String>,
    /// Text that continues an earlier transcript, so the two punctuate as one passage.
    pub prompt: Option<String>,
    /// Whether the answer carries timestamps.
    ///
    /// Unset sends nothing, and the wire's own default is `json`: the prose, with no timestamps.
    pub response_format: Option<TranscriptionResponseFormat>,
    /// Sampling temperature, `0..=1`.
    pub temperature: Option<f32>,
    /// Which timestamps to include.
    ///
    /// Meaningful only with [`TranscriptionResponseFormat::VerboseJson`]: the plain shape carries no
    /// timestamps, so the driver refuses the pair rather than rewriting the format the caller chose.
    pub timestamp_granularities: Vec<Granularity>,
}

impl ProviderOptions for AudioTranscriptionOptions {
    const ID: &'static str = "openai/audio-transcription";
}

/// Which shape a transcript comes back in.
///
/// Two of the wire's spellings. `text`, `srt` and `vtt` are carried nowhere: they are the same words
/// in a format this crate cannot represent better than [`Part::Text`][text] already does, and a
/// caller who names one would get a knob silently rewritten into `json`. The timestamps that `srt`
/// and `vtt` exist for arrive as [`Part::Data`][data] instead, which keeps their structure.
///
/// [text]: crate::message::Part::Text
/// [data]: crate::message::Part::Data
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptionResponseFormat {
    /// The prose and nothing else.
    Json,
    /// The prose plus `segments` and `words`.
    VerboseJson,
}

impl TranscriptionResponseFormat {
    /// The wire word.
    pub(crate) const fn wire(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::VerboseJson => "verbose_json",
        }
    }
}

/// Which timestamps a transcript carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    /// One entry per word.
    Word,
    /// One entry per segment.
    Segment,
}

impl Granularity {
    /// The wire word.
    pub(crate) const fn wire(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Segment => "segment",
        }
    }
}
