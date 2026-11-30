//! What each image endpoint takes.

use crate::inference::ProviderOptions;
use crate::message::MediaSource;

/// What to send with `POST /images/generations`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImagesOptions {
    /// How many images to produce, `1..=10`.
    pub n: Option<u32>,
    /// `WIDTHxHEIGHT`, or `auto`. A string rather than an enum: the newer models accept dimensions
    /// this crate has no list for, and a closed set would refuse requests the provider accepts.
    pub size: Option<String>,
    /// How much effort to spend.
    pub quality: Option<ImageQuality>,
    /// What sits behind a transparent subject.
    pub background: Option<ImageBackground>,
    /// The container the bytes come back in, which decides the media type of the part.
    pub output_format: Option<ImageOutputFormat>,
    /// `0..=100`, and only for `webp` and `jpeg`.
    pub output_compression: Option<u32>,
    /// How permissive the provider's own filter is.
    pub moderation: Option<ImageModeration>,
    /// How many intermediate images to stream, `0..=3`.
    pub partial_images: Option<u32>,
    /// An opaque end-user identifier for the provider's abuse detection.
    pub safety_identifier: Option<String>,
}

impl ProviderOptions for ImagesOptions {
    const ID: &'static str = "openai/images";
}

/// What to send with `POST /images/edits`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImageEditOptions {
    /// The area to repaint: fully transparent pixels are the ones that change.
    ///
    /// A matte rather than a message part, because `Part::Image` already means "an image to edit" and
    /// telling the two apart by their order in the message would be a rule nobody wrote down.
    pub mask: Option<MediaSource>,
    /// How closely to follow the input images' style and subjects.
    pub input_fidelity: Option<InputFidelity>,
    /// How many images to produce, `1..=10`.
    pub n: Option<u32>,
    /// `WIDTHxHEIGHT`, or `auto`.
    pub size: Option<String>,
    /// How much effort to spend.
    pub quality: Option<ImageQuality>,
    /// What sits behind a transparent subject.
    pub background: Option<ImageBackground>,
    /// The container the bytes come back in.
    pub output_format: Option<ImageOutputFormat>,
    /// `0..=100`, and only for `webp` and `jpeg`.
    pub output_compression: Option<u32>,
    /// How many intermediate images to stream, `0..=3`.
    pub partial_images: Option<u32>,
    /// An opaque end-user identifier for the provider's abuse detection.
    pub safety_identifier: Option<String>,
}

impl ProviderOptions for ImageEditOptions {
    const ID: &'static str = "openai/image-edit";
}

/// How much effort an image takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageQuality {
    /// The provider picks.
    Auto,
    /// The standard tier of the older models.
    Standard,
    /// The cheapest.
    Low,
    /// The usual choice of the newer models.
    Medium,
    /// More effort.
    High,
    /// More still.
    Xhigh,
    /// The most.
    Max,
    /// The high tier of the older models.
    Hd,
}

/// What sits behind a transparent subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageBackground {
    /// Transparent where the model produced alpha.
    Transparent,
    /// Filled in.
    Opaque,
    /// The provider picks.
    Auto,
}

/// The container an image comes back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOutputFormat {
    /// `image/png`.
    Png,
    /// `image/webp`.
    Webp,
    /// `image/jpeg`.
    Jpeg,
    /// `image/gif`.
    Gif,
    /// `image/svg+xml`.
    Svg,
}

impl ImageOutputFormat {
    /// The media type this container is.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Svg => "image/svg+xml",
        }
    }

    /// The wire word.
    pub(crate) const fn wire(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Jpeg => "jpeg",
            Self::Gif => "gif",
            Self::Svg => "svg",
        }
    }
}

/// How permissive the provider's own filter is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageModeration {
    /// Less restrictive.
    Low,
    /// The provider's default.
    Auto,
}

/// How closely an edit follows its inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFidelity {
    /// More effort on faces and style.
    High,
    /// Less.
    Low,
}
