//! Wire-compatible `prost` definitions for `libs/hbb_common/protos/leafkvm.proto`.
//!
//! Kept in pure Rust `prost` so `leafkvm-server` does not depend on `hbb_common`.
//! Field numbers and wire types MUST stay identical to `protos/leafkvm.proto`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum Codec {
    Unspecified = 0,
    H264 = 1,
    H265 = 2,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ShmFd {
    #[prost(uint32, tag = "1")]
    pub capacity: u32,
    #[prost(uint32, tag = "2")]
    pub header_size: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct FrameMetadata {
    #[prost(bool, tag = "1")]
    pub is_key: bool,
    #[prost(enumeration = "Codec", tag = "2")]
    pub codec: i32,
    #[prost(int64, tag = "3")]
    pub pts_us: i64,
    #[prost(uint64, tag = "4")]
    pub seq: u64,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct FrameReady {
    #[prost(uint32, tag = "1")]
    pub offset: u32,
    #[prost(uint32, tag = "2")]
    pub length: u32,
    #[prost(message, optional, tag = "3")]
    pub metadata: Option<FrameMetadata>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct VideoInputState {
    #[prost(bool, tag = "1")]
    pub is_connected: bool,
    #[prost(uint32, tag = "2")]
    pub width: u32,
    #[prost(uint32, tag = "3")]
    pub height: u32,
    #[prost(uint32, tag = "4")]
    pub fps_num: u32,
    #[prost(uint32, tag = "5")]
    pub fps_den: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct VideoStreamInfo {
    #[prost(enumeration = "Codec", tag = "1")]
    pub codec: i32,
    #[prost(uint32, tag = "2")]
    pub actual_bitrate_kbps: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SelectEncoder {
    #[prost(enumeration = "Codec", tag = "1")]
    pub codec: i32,
    #[prost(float, tag = "2")]
    pub quality: f32,
    #[prost(enumeration = "Codec", repeated, tag = "3")]
    pub supported_codecs: Vec<i32>,
    #[prost(uint32, tag = "4")]
    pub target_bitrate_kbps: u32,
    #[prost(uint32, tag = "5")]
    pub target_fps: u32,
    #[prost(bool, tag = "6")]
    pub supports_intra_refresh: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SubscribeVideo {
    #[prost(enumeration = "Codec", repeated, tag = "1")]
    pub supported_codecs: Vec<i32>,
    #[prost(enumeration = "Codec", tag = "2")]
    pub preferred_codec: i32,
    #[prost(bool, tag = "3")]
    pub supports_intra_refresh: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestVideoInputState {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestKeyframe {}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum AudioEncoding {
    Unspecified = 0,
    Opus = 1,
    PcmS16Le = 2,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SubscribeAudio {
    #[prost(enumeration = "AudioEncoding", tag = "1")]
    pub preferred_encoding: i32,
    #[prost(uint32, tag = "2")]
    pub sample_rate: u32,
    #[prost(uint32, tag = "3")]
    pub channels: u32,
    #[prost(uint32, tag = "4")]
    pub frame_ms: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioStreamFormat {
    #[prost(bool, tag = "1")]
    pub present: bool,
    #[prost(enumeration = "AudioEncoding", tag = "2")]
    pub encoding: i32,
    #[prost(uint32, tag = "3")]
    pub sample_rate: u32,
    #[prost(uint32, tag = "4")]
    pub channels: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioChunk {
    #[prost(int64, tag = "1")]
    pub pts_us: i64,
    #[prost(bytes = "vec", tag = "2")]
    pub data: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, prost::Message)]
pub struct OpenInput {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct InputKeyEvent {
    #[prost(uint32, tag = "1")]
    pub evdev_code: u32,
    #[prost(bool, tag = "2")]
    pub down: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ReleaseAllKeys {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MouseAbs {
    #[prost(uint32, tag = "1")]
    pub x: u32,
    #[prost(uint32, tag = "2")]
    pub y: u32,
    #[prost(uint32, tag = "3")]
    pub buttons: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MouseRel {
    #[prost(sint32, tag = "1")]
    pub dx: i32,
    #[prost(sint32, tag = "2")]
    pub dy: i32,
    #[prost(uint32, tag = "3")]
    pub buttons: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct MouseWheel {
    #[prost(sint32, tag = "1")]
    pub dx: i32,
    #[prost(sint32, tag = "2")]
    pub dy: i32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct InputEvent {
    #[prost(bytes = "vec", tag = "1")]
    pub payload: Vec<u8>,
    #[prost(oneof = "input_event::Event", tags = "2, 3, 4, 5, 6")]
    pub event: Option<input_event::Event>,
}

pub mod input_event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Event {
        #[prost(message, tag = "2")]
        Key(super::InputKeyEvent),
        #[prost(message, tag = "3")]
        ReleaseAll(super::ReleaseAllKeys),
        #[prost(message, tag = "4")]
        MouseAbs(super::MouseAbs),
        #[prost(message, tag = "5")]
        MouseRel(super::MouseRel),
        #[prost(message, tag = "6")]
        MouseWheel(super::MouseWheel),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct KeyboardLed {
    #[prost(bool, tag = "1")]
    pub num_lock: bool,
    #[prost(bool, tag = "2")]
    pub caps_lock: bool,
    #[prost(bool, tag = "3")]
    pub scroll_lock: bool,
}

// ---------------------------------------------------------------------------
// Envelopes
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, prost::Message)]
pub struct Down {
    #[prost(oneof = "down::Union", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub union: Option<down::Union>,
}

pub mod down {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Union {
        #[prost(message, tag = "1")]
        ShmFd(super::ShmFd),
        #[prost(message, tag = "2")]
        FrameReady(super::FrameReady),
        #[prost(message, tag = "3")]
        VideoInputState(super::VideoInputState),
        #[prost(message, tag = "4")]
        StreamInfo(super::VideoStreamInfo),
        #[prost(message, tag = "5")]
        AudioFormat(super::AudioStreamFormat),
        #[prost(message, tag = "6")]
        AudioChunk(super::AudioChunk),
        #[prost(message, tag = "7")]
        KeyboardLed(super::KeyboardLed),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Up {
    #[prost(oneof = "up::Union", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub union: Option<up::Union>,
}

pub mod up {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Union {
        #[prost(message, tag = "1")]
        SelectEncoder(super::SelectEncoder),
        #[prost(message, tag = "2")]
        InputEvent(super::InputEvent),
        #[prost(message, tag = "3")]
        SubscribeVideo(super::SubscribeVideo),
        #[prost(message, tag = "4")]
        RequestVideoInputState(super::RequestVideoInputState),
        #[prost(message, tag = "5")]
        RequestKeyframe(super::RequestKeyframe),
        #[prost(message, tag = "6")]
        SubscribeAudio(super::SubscribeAudio),
        #[prost(message, tag = "7")]
        OpenInput(super::OpenInput),
    }
}
