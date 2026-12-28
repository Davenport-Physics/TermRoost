//! The file tab for music and videos. Opening a file from the tree asks it
//! to play. Restoring the tab or showing a file for an agent never does.
//!
//! One file plays at a time: starting another stops it where it is. Music
//! plays on while its tab is hidden, until the tab closes; a video stops
//! once it is off screen. A speaker marks the file that plays on its tab,
//! its session and its project, and mutes it when clicked.

mod audio;
mod playback;
mod video;
mod view;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use iced::Task;
use iced::advanced::image;
use termroost_core::Machine;
use termroost_core::files::FsError;

use super::{DocId, DocKind, EditorMsg, OpenAs, OpenFile};
use crate::app::{App, Message};
use crate::files::try_on_thread;
use audio::Waveform;
pub(crate) use playback::Playback;
pub(crate) use view::speaker;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Video,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp3" | "wav" | "wave" | "flac" | "ogg" | "oga" | "m4a" | "aac" | "aif" | "aiff" => Some(Kind::Audio),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "mpg" | "mpeg" | "ogv" | "wmv" | "flv" => Some(Kind::Video),
        _ => None,
    }
}

#[derive(Default)]
struct Copies(OnceLock<Result<tempfile::TempDir, String>>);

impl Copies {
    fn save(&self, bytes: &[u8]) -> Result<Arc<tempfile::TempPath>, String> {
        let dir =
            self.0.get_or_init(|| tempfile::tempdir().map_err(|e| e.to_string())).as_ref().map_err(Clone::clone)?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        file.write_all(bytes).map_err(|e| e.to_string())?;
        Ok(Arc::new(file.into_temp_path()))
    }
}

/// Workers hold a shared lock while they use local media. At exit, wait
/// for those sections to finish and remove even copies in queued messages.
/// A slow SSH download holds no lock and cannot create a file after shutdown.
#[derive(Clone, Default)]
pub(crate) struct Workers {
    cancel: video::Cancel,
    copies: Arc<RwLock<Copies>>,
}

impl Workers {
    fn run<T>(&self, work: impl FnOnce(&Copies) -> Result<T, String>) -> Result<T, String> {
        let copies = self.copies.read().unwrap();
        if self.cancel.stopped() {
            return Err("Player closed".into());
        }
        work(&copies)
    }

    pub(crate) fn shutdown(&self) {
        self.cancel.stop();
        if let Some(Ok(dir)) = self.copies.write().unwrap().0.take()
            && let Err(e) = dir.close()
        {
            tracing::warn!(error = %e, "could not remove temporary media");
        }
    }
}

#[derive(Clone, Debug)]
pub struct Info {
    duration: Option<Duration>,
    channels: u16,
    rate: u32,
    video: Option<video::Size>,
    // Kept until both the tab and the last decoder let go of it.
    copy: Option<Arc<tempfile::TempPath>>,
}

impl Info {
    fn read(machine: &Machine, path: &Path, workers: &Workers) -> Result<Self, String> {
        let kind = kind_of(path).ok_or("unknown media type")?;
        // Stream local files from disk. The SSH helper sends a file in one
        // response, at most 48 MiB including base64 and the JSON envelope.
        let bytes = if machine.is_remote() {
            let (_, bytes) = machine.read_file(path, 32 << 20).map_err(|e| match e {
                FsError::TooLarge => "remote media files can be at most 32 MB".to_owned(),
                e => e.to_string(),
            })?;
            Some(bytes)
        } else {
            if !machine.metadata(path).map_err(|e| e.to_string())?.is_file {
                return Err(FsError::NotAFile.to_string());
            }
            None
        };
        workers.run(|copies| {
            let copy = bytes.as_deref().map(|bytes| copies.save(bytes)).transpose()?;
            let source = copy.as_ref().map_or(path, |file| file.as_ref().as_ref());
            let mut info = match kind {
                Kind::Audio => audio::probe(source)?,
                Kind::Video => video::probe(source, &workers.cancel)?,
            };
            info.copy = copy;
            Ok(info)
        })
    }

    fn source<'a>(&'a self, path: &'a Path) -> &'a Path {
        self.copy.as_ref().map_or(path, |file| file.as_ref().as_ref())
    }
}

#[derive(Debug)]
pub struct MediaDoc {
    info: Arc<Info>,
    waveform: Option<Arc<Waveform>>,
    // Keep the current texture resident until its replacement is ready.
    picture: Option<image::Allocation>,
    uploading: Option<image::Id>,
    position: Duration,
    // While dragging the slider, only the thumb and the time move. One
    // seek on release, even for a video which needs new decoders.
    dragging: Option<Duration>,
    volume: f32,
    /// Silenced from its speaker, keeping its volume for when it isn't.
    muted: bool,
    levels: [f32; 2],
    error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Action {
    Waveform(Result<Arc<Waveform>, String>),
    Uploaded(image::Id, Result<image::Allocation, image::Error>),
    Toggle,
    Stop,
    Drag(f32),
    Release,
    Seek(f32),
    Volume(f32),
    /// Mute it, or turn its sound back on.
    Mute,
}

/// The file that plays with sound: on which tab, and whether it is muted.
#[derive(Clone, Debug)]
pub(crate) struct Sounding {
    pub doc: DocId,
    pub tab: termroost_core::TabId,
    pub name: String,
    pub muted: bool,
}

impl App {
    pub(super) fn read_media(&self, id: DocId, path: PathBuf) -> Task<Message> {
        let machine = self.doc_machine(id);
        let workers = self.media_workers.clone();
        try_on_thread(move || Info::read(&machine, &path, &workers))
            .map(move |r| Message::Editor(EditorMsg::MediaLoaded(id, r)))
    }

    pub(super) fn media_loaded(&mut self, id: DocId, info: Info) -> Task<Message> {
        self.shown_before.remove(&id);
        let Some(doc) = self.doc_mut(id).filter(|d| matches!(d.kind, DocKind::Loading)) else {
            return Task::none();
        };
        let info = Arc::new(info);
        let path = doc.path.clone();
        doc.kind = DocKind::Media(Box::new(MediaDoc {
            info: info.clone(),
            waveform: None,
            picture: None,
            uploading: None,
            position: Duration::ZERO,
            dragging: None,
            volume: 1.0,
            muted: false,
            levels: [0.0; 2],
            error: None,
        }));
        if info.video.is_some() {
            return Task::none();
        }
        // Read ahead independently of playback. Stop when the worker is
        // the only owner left, so closing a long track cancels the scan.
        let workers = self.media_workers.clone();
        try_on_thread(move || {
            workers.run(|_| {
                audio::waveform(info.source(&path), || workers.cancel.stopped() || Arc::strong_count(&info) == 1)
                    .map(Arc::new)
            })
        })
        .map(move |r| Message::Editor(EditorMsg::Media(id, Action::Waveform(r))))
    }

    /// A click in Files, including on an already open, paused track. It
    /// stops whatever else plays.
    pub(crate) fn play_opened_media(&mut self, id: DocId) {
        let Some((_, doc)) = self.doc(id) else { return };
        if matches!(doc.kind, DocKind::Media(_) | DocKind::Restored(OpenAs::Media))
            || matches!(doc.kind, DocKind::Loading) && kind_of(&doc.path).is_some()
        {
            if !self.playing(id) {
                self.play(id);
            }
        }
    }

    /// Plays `id` from where it is, in place of whatever played.
    fn play(&mut self, id: DocId) {
        self.playback = Some(Playback::new(id, false));
        // Its own frames take the place of the still.
        if self.preview.as_ref().is_some_and(|p| p.id == id) {
            self.preview = None;
        }
    }

    fn playing(&self, id: DocId) -> bool {
        self.playback.as_ref().is_some_and(|p| p.id == id && !p.preview)
    }

    /// The file playing with sound, once it has been read.
    pub(crate) fn sounding(&self) -> Option<Sounding> {
        let (tab, doc) = self.doc(self.playback.as_ref()?.id)?;
        let DocKind::Media(media) = &doc.kind else { return None };
        (media.info.channels > 0).then(|| Sounding { doc: doc.id, tab, name: doc.label(), muted: media.muted })
    }

    fn media_mut(&mut self, id: DocId) -> Option<&mut MediaDoc> {
        match &mut self.doc_mut(id)?.kind {
            DocKind::Media(media) => Some(media),
            _ => None,
        }
    }

    /// Whether the file playing goes on: music does as long as its tab is
    /// open, a video while it is on screen.
    fn plays_on(&self, id: DocId) -> bool {
        let Some((_, doc)) = self.doc(id) else { return false };
        let video = match &doc.kind {
            DocKind::Media(media) => media.info.video.is_some(),
            _ => kind_of(&doc.path) == Some(Kind::Video),
        };
        !video || self.on_screen(id)
    }

    /// Lets go of the frames on their way to a file whose player stopped.
    fn drop_frames(&mut self, id: DocId) {
        if let Some(media) = self.media_mut(id) {
            media.dragging = None;
            media.uploading = None;
        }
    }

    /// Run after any change of session, file or settings. Dropping the
    /// receiver stops its worker and discards any frames still on the way.
    pub(crate) fn sync_playback(&mut self) {
        if let Some(id) = self.playback.as_ref().map(|p| p.id)
            && !self.plays_on(id)
        {
            self.playback = None;
            self.drop_frames(id);
        }
        if let Some(id) = self.preview.as_ref().map(|p| p.id)
            && !self.on_screen(id)
        {
            self.preview = None;
            self.drop_frames(id);
        }
        // An agent may open a video in a background session, or loading
        // may finish while another tab is on screen. Music playing in
        // another tab leaves the video its still.
        if self.preview.is_none()
            && let Some(OpenFile { id, kind: DocKind::Media(media), .. }) = self.shown_doc()
            && self.on_screen(*id)
            && !self.playing(*id)
            && media.info.video.is_some()
            && media.picture.is_none()
            && media.uploading.is_none()
            && media.error.is_none()
        {
            self.preview = Some(Playback::new(*id, true));
        }
        self.start_player(false);
        self.start_player(true);
    }

    /// Starts the player that plays, or the one that draws a still, once its
    /// file has been read.
    fn start_player(&mut self, preview: bool) {
        let player = if preview { &self.preview } else { &self.playback };
        let Some(player) = player.as_ref().filter(|p| !p.started()) else { return };
        let id = player.id;
        let Some(OpenFile { path, kind: DocKind::Media(media), .. }) = self.doc_mut(id) else { return };
        if !preview && Some(media.position) == media.info.duration {
            media.position = Duration::ZERO;
        }
        media.uploading = None;
        media.error = None;
        media.levels = [0.0; 2];
        let (path, info, position, volume) = (path.clone(), (*media.info).clone(), media.position, media.heard());
        let workers = self.media_workers.clone();
        let player = if preview { &mut self.preview } else { &mut self.playback };
        if let Some(player) = player {
            player.start(path, info, position, volume, workers);
        }
    }

    /// How often to read what the players sent: for every frame while one's
    /// file is on screen, else just often enough to see the music end.
    pub(crate) fn media_tick_every(&self) -> Option<Duration> {
        let started = || [&self.playback, &self.preview].into_iter().flatten().filter(|p| p.started());
        started().next()?;
        Some(if started().any(|p| self.on_screen(p.id)) {
            Duration::from_secs(1) / playback::FPS
        } else {
            Duration::from_millis(250)
        })
    }

    pub(super) fn update_media(&mut self, id: DocId, action: Action) -> Task<Message> {
        let playing = self.playing(id);
        let Some(media) = self.media_mut(id) else { return Task::none() };
        match action {
            Action::Uploaded(frame, result) => {
                if media.uploading == Some(frame) {
                    media.uploading = None;
                    match result {
                        Ok(texture) => media.picture = Some(texture),
                        Err(e) => {
                            media.error = Some(format!("Can't display video: {e}"));
                            if playing {
                                self.playback = None;
                            }
                            if self.preview.as_ref().is_some_and(|p| p.id == id) {
                                self.preview = None;
                            }
                        }
                    }
                }
            }
            Action::Waveform(Ok(wave)) => {
                if media.info.duration == Some(media.position) {
                    media.position = wave.duration;
                }
                Arc::make_mut(&mut media.info).duration = Some(wave.duration);
                media.waveform = Some(wave);
            }
            Action::Waveform(Err(e)) => media.error = Some(format!("Can't draw the waveform: {e}")),
            Action::Toggle if playing => self.playback = None,
            Action::Toggle => self.play(id),
            // Moving the volume is asking to hear it.
            Action::Volume(volume) => {
                media.volume = volume;
                media.muted = false;
                self.set_heard(id);
            }
            Action::Mute => {
                media.muted = !media.muted;
                self.set_heard(id);
            }
            Action::Drag(fraction) => media.dragging = media.info.duration.map(|d| d.mul_f64(f64::from(fraction))),
            Action::Release | Action::Seek(_) | Action::Stop => {
                let target = match action {
                    Action::Seek(fraction) => {
                        media.info.duration.map(|d| d.mul_f64(f64::from(fraction.clamp(0.0, 1.0))))
                    }
                    Action::Stop => Some(Duration::ZERO),
                    _ => media.dragging.take(),
                };
                let Some(target) = target else { return Task::none() };
                media.position = target;
                media.dragging = None;
                let video = media.info.video.is_some();
                let resume = playing && !matches!(action, Action::Stop) && Some(target) != media.info.duration;
                if resume {
                    self.play(id);
                } else {
                    // Only this file's player: music elsewhere plays on.
                    if playing {
                        self.playback = None;
                    }
                    if video {
                        self.preview = Some(Playback::new(id, true));
                    }
                }
            }
        }
        Task::none()
    }

    /// Passes a file's volume to its player, if it plays.
    fn set_heard(&self, id: DocId) {
        if let (Some(player), Some((_, OpenFile { kind: DocKind::Media(media), .. }))) =
            (self.playback.as_ref().filter(|p| p.id == id), self.doc(id))
        {
            player.set_volume(media.heard());
        }
    }

    pub(super) fn media_tick(&mut self) -> Task<Message> {
        let playing = self.tick_player(false);
        let still = self.tick_player(true);
        Task::batch([playing, still])
    }

    fn tick_player(&mut self, preview: bool) -> Task<Message> {
        let player = if preview { &self.preview } else { &self.playback };
        let Some(player) = player else { return Task::none() };
        let id = player.id;
        // At most one upload in flight. The bounded playback channel keeps
        // the newest frames if the renderer falls behind.
        if let Some((_, OpenFile { kind: DocKind::Media(media), .. })) = self.doc(id)
            && media.uploading.is_some()
        {
            return Task::none();
        }
        let Some(event) = player.next() else { return Task::none() };
        let stop = |app: &mut Self| {
            if preview {
                app.preview = None;
            } else {
                app.playback = None;
            }
        };
        let Some(media) = self.media_mut(id) else { return Task::none() };
        match event {
            playback::Event::Frame { position, levels, picture } => {
                media.position = position;
                media.levels = levels;
                if let Some(frame) = picture {
                    return media.upload(id, frame);
                }
            }
            playback::Event::Warning(e) => media.error = Some(e),
            playback::Event::End => {
                if !preview {
                    media.position = media.info.duration.unwrap_or_default();
                }
                stop(self);
            }
            playback::Event::Preview(picture) => {
                let upload = media.upload(id, picture);
                stop(self);
                return upload;
            }
            playback::Event::Failed(e) => {
                media.error = Some(e);
                stop(self);
            }
        }
        Task::none()
    }
}

impl MediaDoc {
    /// The volume it plays at: none while muted.
    fn heard(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume }
    }

    fn upload(&mut self, id: DocId, picture: image::Handle) -> Task<Message> {
        let frame = picture.id();
        if self.picture.as_ref().is_some_and(|p| p.handle().id() == frame) {
            return Task::none();
        }
        self.uploading = Some(frame);
        iced_runtime::image::allocate(picture)
            .map(move |result| Message::Editor(EditorMsg::Media(id, Action::Uploaded(frame, result))))
    }
}

#[cfg(test)]
mod tests;
