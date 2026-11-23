//! What a cast item is.
//!
//! A DLNA controller hands over a URI and nothing else, so the kind has to be
//! read off the filename: it decides which DIDL-Lite class the controller is
//! told about — a photo announced as a video item is a grey tile on a TV — and
//! whether a still can reach MediaEngine at all.

/// What kind of item a track is. Drives the renderer choice and the DIDL class,
/// nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
    Image,
}

impl MediaKind {
    /// Classified from the URI, because a DLNA controller hands over nothing else.
    ///
    /// Ambiguous containers (`mp4`, `m4a`) answer `Video`: a wrong guess there is
    /// harmless, since timed items advance on the engine's own `Ended`. A wrong
    /// guess the other way would strand a player on something that never ends.
    pub fn from_uri(uri: &str) -> Self {
        let lower = uri.to_ascii_lowercase();
        let path = lower.split(['?', '#']).next().unwrap_or(&lower);
        if [
            ".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp", ".heic", ".heif", ".avif",
        ]
        .iter()
        .any(|ext| path.ends_with(ext))
        {
            return MediaKind::Image;
        }
        if [
            ".mp3", ".wav", ".aac", ".flac", ".ogg", ".oga", ".wma", ".m4a", ".mka", ".opus",
        ]
        .iter()
        .any(|ext| path.ends_with(ext))
        {
            return MediaKind::Audio;
        }
        MediaKind::Video
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Video => "video",
            MediaKind::Audio => "audio",
            MediaKind::Image => "image",
        }
    }
}

/// One cast item.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// Stable handle for the native API. A track that arrived from a controller
    /// has no id of its own, so it derives one from its URI.
    pub id: String,
    pub uri: String,
    pub title: String,
    pub kind: MediaKind,
}

impl Track {
    pub fn new(id: impl Into<String>, uri: impl Into<String>, title: impl Into<String>) -> Self {
        let uri = uri.into();
        let kind = MediaKind::from_uri(&uri);
        Self {
            id: id.into(),
            uri,
            title: title.into(),
            kind,
        }
    }

    /// A track from a URI alone, the way a DLNA controller hands it over. The
    /// title falls back to the last path segment, which is what a controller with
    /// no metadata still expects to see on the big screen.
    pub fn from_uri(uri: impl Into<String>) -> Self {
        let uri = uri.into();
        let title = uri
            .split(['?', '#'])
            .next()
            .and_then(|path| path.rsplit('/').next().map(str::to_string))
            .unwrap_or_default();
        let id = format!("uri:{uri}");
        Self::new(id, uri, title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_names_the_item_a_controller_drew() {
        assert_eq!(MediaKind::from_uri("http://h/a.MP4"), MediaKind::Video);
        assert_eq!(MediaKind::from_uri("http://h/song.m4a"), MediaKind::Audio);
        assert_eq!(MediaKind::from_uri("http://h/pic.jpeg"), MediaKind::Image);
        // A query string is not part of the file name.
        assert_eq!(
            MediaKind::from_uri("http://h/pic.png?v=2&w=1"),
            MediaKind::Image
        );
    }

    #[test]
    fn a_uri_track_titles_itself_from_the_last_segment() {
        let track = Track::from_uri("http://192.168.0.9:7878/media/年度总结.mp4?t=1");
        assert_eq!(track.title, "年度总结.mp4");
        assert_eq!(track.id, "uri:http://192.168.0.9:7878/media/年度总结.mp4?t=1");
        assert_eq!(track.kind, MediaKind::Video);
    }
}
