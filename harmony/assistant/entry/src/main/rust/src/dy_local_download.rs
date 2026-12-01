use std::{
    ffi::{CString, c_char, c_void},
    io::ErrorKind,
    os::fd::AsRawFd,
    path::PathBuf,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use loki_service_proxy::{
    download::{DownloadError, DownloadedFile, FileError},
    error::{CancelledReason, NetworkReason, ResponsError},
};
use serde::Serialize;
use tempfile::NamedTempFile;
use url::Url;

#[derive(Clone, Default)]
pub(crate) struct DyLocalDownload {
    cancelled: Arc<AtomicBool>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum DyLocalDownloadError {
    Download(DownloadError),
    Media {
        kind: &'static str,
        message: &'static str,
    },
}

impl From<DownloadError> for DyLocalDownloadError {
    fn from(error: DownloadError) -> Self {
        Self::Download(error)
    }
}

impl From<FileError> for DyLocalDownloadError {
    fn from(error: FileError) -> Self {
        Self::Download(error.into())
    }
}

fn media_error() -> DyLocalDownloadError {
    DyLocalDownloadError::Media {
        kind: "local_media",
        message: "手机无法读取或封装视频源",
    }
}

impl DyLocalDownload {
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn check_cancelled(&self) -> Result<(), DyLocalDownloadError> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(
                DownloadError::from(ResponsError::from(CancelledReason::UserRequested)).into(),
            );
        }
        Ok(())
    }

    pub(crate) async fn download_to_file(
        self,
        source: String,
        path: PathBuf,
        duration_seconds: u32,
    ) -> Result<DownloadedFile, DyLocalDownloadError> {
        self.check_cancelled()?;
        let url = Url::parse(&source)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.domain().is_some_and(|domain| {
                        domain.ends_with(".qnlycc.cn") || domain.ends_with(".tjyyjk.cn")
                    })
            })
            .ok_or_else(|| {
                DownloadError::from(ResponsError::from(NetworkReason::InvalidResponse))
            })?;
        tokio::task::spawn_blocking(move || self.write_file(url, path, duration_seconds))
            .await
            .map_err(|_| media_error())?
    }

    fn write_file(
        &self,
        url: Url,
        path: PathBuf,
        duration_seconds: u32,
    ) -> Result<DownloadedFile, DyLocalDownloadError> {
        self.check_cancelled()?;
        let parent = path
            .parent()
            .filter(|_| path.is_absolute() && path.file_name().is_some())
            .ok_or(FileError::OpenFailed)?;
        match path.symlink_metadata() {
            Ok(_) => return Err(FileError::DestinationExists.into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(FileError::OpenFailed.into()),
        }
        let file = NamedTempFile::new_in(parent).map_err(|_| FileError::OpenFailed)?;
        self.remux(url, file.as_file().as_raw_fd(), duration_seconds)?;
        file.as_file()
            .sync_all()
            .map_err(|_| FileError::WriteFailed)?;
        let bytes_written = file
            .as_file()
            .metadata()
            .map_err(|_| FileError::WriteFailed)?
            .len();
        self.check_cancelled()?;
        file.persist_noclobber(&path).map_err(|error| {
            if error.error.kind() == ErrorKind::AlreadyExists {
                FileError::DestinationExists
            } else {
                FileError::PublishFailed
            }
        })?;
        Ok(DownloadedFile {
            path,
            bytes_written,
        })
    }

    fn remux(
        &self,
        url: Url,
        output: i32,
        duration_seconds: u32,
    ) -> Result<(), DyLocalDownloadError> {
        let mut uri = CString::new(url.as_str())
            .map_err(|_| media_error())?
            .into_bytes_with_nul();
        let source = FormatHandle::new(
            unsafe { OH_AVSource_CreateWithURI(uri.as_mut_ptr().cast()) },
            OH_AVSource_Destroy,
        )?;
        let metadata = Format::new(unsafe { OH_AVSource_GetSourceFormat(source.ptr()) })?;
        let track_count = metadata.value(unsafe { OH_MD_KEY_TRACK_COUNT })?;
        let demuxer = FormatHandle::new(
            unsafe { OH_AVDemuxer_CreateWithSource(source.ptr()) },
            OH_AVDemuxer_Destroy,
        )?;
        let muxer = FormatHandle::new(
            unsafe { OH_AVMuxer_Create(output, MP4_FORMAT) },
            OH_AVMuxer_Destroy,
        )?;
        let mut tracks = Vec::with_capacity(2);
        for input_index in 0..track_count.max(0) as u32 {
            let format =
                Format::new(unsafe { OH_AVSource_GetTrackFormat(source.ptr(), input_index) })?;
            let kind = format.value(unsafe { OH_MD_KEY_TRACK_TYPE })?;
            if !matches!(kind, AUDIO | VIDEO)
                || tracks.iter().any(|track: &Track| track.kind == kind)
            {
                continue;
            }
            let mut output_index = 0;
            checked(unsafe {
                OH_AVMuxer_AddTrack(muxer.ptr(), &mut output_index, format.0.as_ptr())
            })?;
            checked(unsafe { OH_AVDemuxer_SelectTrackByID(demuxer.ptr(), input_index) })?;
            tracks.push(Track::new(kind, input_index, output_index as u32)?);
        }
        if !tracks.iter().any(|track| track.kind == VIDEO) {
            return Err(media_error());
        }
        self.check_cancelled()?;
        checked(unsafe { OH_AVMuxer_Start(muxer.ptr()) })?;
        let mut first_video_pts: Option<i64> = None;
        let mut last_video_pts = i64::MIN;
        loop {
            self.check_cancelled()?;
            for track in &mut tracks {
                track.read_next(&demuxer)?;
            }
            let Some((track, sample)) = tracks
                .iter_mut()
                .filter_map(|track| track.sample.map(|sample| (track, sample)))
                .min_by_key(|(_, sample)| sample.pts)
            else {
                break;
            };
            checked(unsafe {
                OH_AVMuxer_WriteSampleBuffer(muxer.ptr(), track.output_index, track.buffer.ptr())
            })?;
            if track.kind == VIDEO && sample.flags & CODEC_DATA == 0 {
                first_video_pts = Some(first_video_pts.unwrap_or(sample.pts).min(sample.pts));
                last_video_pts = last_video_pts.max(sample.pts);
            }
            track.sample = None;
        }
        checked(unsafe { OH_AVMuxer_Stop(muxer.ptr()) })?;
        let video_duration =
            last_video_pts.saturating_sub(first_video_pts.ok_or_else(media_error)?);
        // 搜索时长以整秒给出，允许舍入和最后一帧造成的偏差。
        let minimum_duration = i64::from(duration_seconds.saturating_sub(1)) * 1_000_000;
        if video_duration < minimum_duration {
            return Err(media_error());
        }
        Ok(())
    }
}

const AUDIO: i32 = 0;
const VIDEO: i32 = 1;
const MP4_FORMAT: i32 = 2;
const END_OF_STREAM: u32 = 1;
const CODEC_DATA: u32 = 1 << 3;

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct BufferAttributes {
    pts: i64,
    size: i32,
    offset: i32,
    flags: u32,
}

struct Track {
    kind: i32,
    input_index: u32,
    output_index: u32,
    buffer: FormatHandle,
    sample: Option<BufferAttributes>,
    ended: bool,
}

impl Track {
    fn new(kind: i32, input_index: u32, output_index: u32) -> Result<Self, DyLocalDownloadError> {
        let capacity = if kind == VIDEO {
            8 * 1024 * 1024
        } else {
            256 * 1024
        };
        Ok(Self {
            kind,
            input_index,
            output_index,
            buffer: FormatHandle::new(
                unsafe { OH_AVBuffer_Create(capacity) },
                OH_AVBuffer_Destroy,
            )?,
            sample: None,
            ended: false,
        })
    }

    fn read_next(&mut self, demuxer: &FormatHandle) -> Result<(), DyLocalDownloadError> {
        while !self.ended && self.sample.is_none() {
            checked(unsafe {
                OH_AVDemuxer_ReadSampleBuffer(demuxer.ptr(), self.input_index, self.buffer.ptr())
            })?;
            let mut sample = BufferAttributes::default();
            checked(unsafe { OH_AVBuffer_GetBufferAttr(self.buffer.ptr(), &mut sample) })?;
            self.ended = sample.flags & END_OF_STREAM != 0;
            if sample.size > 0 {
                self.sample = Some(sample);
            }
        }
        Ok(())
    }
}

fn checked(status: i32) -> Result<(), DyLocalDownloadError> {
    if status == 0 {
        Ok(())
    } else {
        Err(media_error())
    }
}

struct FormatHandle {
    pointer: NonNull<c_void>,
    destroy: unsafe extern "C" fn(*mut c_void) -> i32,
}

impl FormatHandle {
    fn new(
        pointer: *mut c_void,
        destroy: unsafe extern "C" fn(*mut c_void) -> i32,
    ) -> Result<Self, DyLocalDownloadError> {
        Ok(Self {
            pointer: NonNull::new(pointer).ok_or_else(media_error)?,
            destroy,
        })
    }

    fn ptr(&self) -> *mut c_void {
        self.pointer.as_ptr()
    }
}

impl Drop for FormatHandle {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.ptr()) };
    }
}

struct Format(NonNull<c_void>);

impl Format {
    fn new(pointer: *mut c_void) -> Result<Self, DyLocalDownloadError> {
        NonNull::new(pointer).map(Self).ok_or_else(media_error)
    }

    fn value(&self, key: *const c_char) -> Result<i32, DyLocalDownloadError> {
        let mut value = 0;
        if unsafe { OH_AVFormat_GetIntValue(self.0.as_ptr(), key, &mut value) } {
            Ok(value)
        } else {
            Err(media_error())
        }
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        unsafe { OH_AVFormat_Destroy(self.0.as_ptr()) };
    }
}

#[link(name = "native_media_codecbase")]
unsafe extern "C" {
    static OH_MD_KEY_TRACK_COUNT: *const c_char;
    static OH_MD_KEY_TRACK_TYPE: *const c_char;
}

#[link(name = "native_media_core")]
unsafe extern "C" {
    fn OH_AVFormat_GetIntValue(format: *mut c_void, key: *const c_char, value: *mut i32) -> bool;
    fn OH_AVFormat_Destroy(format: *mut c_void);
    fn OH_AVBuffer_Create(capacity: i32) -> *mut c_void;
    fn OH_AVBuffer_Destroy(buffer: *mut c_void) -> i32;
    fn OH_AVBuffer_GetBufferAttr(buffer: *mut c_void, attrs: *mut BufferAttributes) -> i32;
}

#[link(name = "native_media_avsource")]
unsafe extern "C" {
    fn OH_AVSource_CreateWithURI(uri: *mut c_char) -> *mut c_void;
    fn OH_AVSource_Destroy(source: *mut c_void) -> i32;
    fn OH_AVSource_GetSourceFormat(source: *mut c_void) -> *mut c_void;
    fn OH_AVSource_GetTrackFormat(source: *mut c_void, index: u32) -> *mut c_void;
}

#[link(name = "native_media_avdemuxer")]
unsafe extern "C" {
    fn OH_AVDemuxer_CreateWithSource(source: *mut c_void) -> *mut c_void;
    fn OH_AVDemuxer_Destroy(demuxer: *mut c_void) -> i32;
    fn OH_AVDemuxer_SelectTrackByID(demuxer: *mut c_void, index: u32) -> i32;
    fn OH_AVDemuxer_ReadSampleBuffer(demuxer: *mut c_void, index: u32, buffer: *mut c_void) -> i32;
}

#[link(name = "native_media_avmuxer")]
unsafe extern "C" {
    fn OH_AVMuxer_Create(fd: i32, format: i32) -> *mut c_void;
    fn OH_AVMuxer_Destroy(muxer: *mut c_void) -> i32;
    fn OH_AVMuxer_AddTrack(muxer: *mut c_void, index: *mut i32, format: *mut c_void) -> i32;
    fn OH_AVMuxer_Start(muxer: *mut c_void) -> i32;
    fn OH_AVMuxer_WriteSampleBuffer(muxer: *mut c_void, index: u32, buffer: *mut c_void) -> i32;
    fn OH_AVMuxer_Stop(muxer: *mut c_void) -> i32;
}
