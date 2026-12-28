use std::process::Command;
use std::time::Instant;

use iced::advanced::image::Renderer as _;
use iced::advanced::renderer::{Headless, Renderer as _};
use iced::futures::{FutureExt, StreamExt, executor::block_on};
use iced_test::runtime;

use super::*;
use crate::connections::tests::shot;
use crate::editor::{FileEditor, tests::app_with_a_project};
use crate::files::FilesMsg;

// One second of stereo PCM. Different levels and opposite polarities make
// averaging the channels or losing a brief peak show up in the tests.
fn music(dir: &Path) -> PathBuf {
    let path = dir.join("two channels.WAV");
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((64000u32 + 36).to_le_bytes());
    bytes.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(64000u32.to_le_bytes());
    bytes.extend(b"\x04\0\x10\0data");
    bytes.extend(64000u32.to_le_bytes());
    for i in 0..16000 {
        let peak = (i as f32 * 0.003).sin().abs();
        bytes.extend(if i == 7777 { i16::MIN } else { (-16384.0 * peak) as i16 }.to_le_bytes());
        bytes.extend(((8192.0 * peak) as i16).to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn music_has_a_waveform_a_duration_and_separate_levels() {
    let dir = tempfile::tempdir().unwrap();
    let path = music(dir.path());
    let info = Info::read(&Machine::Local, &path, &Workers::default()).unwrap();
    assert_eq!((info.rate, info.channels), (16000, 2));
    let wave = audio::waveform(&path, || false).unwrap();
    assert_eq!(wave.duration, Duration::from_secs(1));
    assert_eq!(wave.peaks.len(), 8000);
    assert_eq!(wave.peaks[7777 / 2].0, -1.0);
    let samples: Vec<_> = audio::decoder(&path, Duration::from_millis(500)).unwrap().collect();
    assert_eq!(samples.len(), 16000);
    let [left, right] = audio::levels(&samples, 2);
    assert!((left - 0.5).abs() < 0.001 && (right - 0.25).abs() < 0.001);
    assert_eq!(audio::levels(&[0.0, -0.5, 0.1], 1), [0.5, 0.0]);
    std::fs::write(&path, "broken").unwrap();
    assert!(Info::read(&Machine::Local, &path, &Workers::default()).is_err());
}

#[test]
fn a_click_in_files_plays_and_going_back_to_the_terminals_does_not_stop_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = music(dir.path());
    let mut app = app_with_a_project(dir.path(), dir.path());
    app.prefs.file_editor = FileEditor::Terminal;
    let click = || Message::Files(FilesMsg::Open(path.clone()));
    let _ = app.update(click());
    let doc = app.shown_doc().unwrap();
    let id = doc.id;
    assert!(!doc.goes_to_lines() && matches!(doc.kind, DocKind::Loading));
    assert!(app.playing(id));

    // The file finishes loading after the user has gone back to the
    // terminals, and plays on. Pause it before an update starts a real
    // sound device.
    let _ = app.update(Message::Editor(EditorMsg::Show(None)));
    assert!(app.playing(id));
    let _ = app.media_loaded(id, Info::read(&Machine::Local, &path, &Workers::default()).unwrap());
    let _ = app.update_media(id, Action::Toggle);
    let _ = app.update(Message::Editor(EditorMsg::Show(Some(id))));
    assert!(app.playback.is_none());
    let _ = app.update_media(id, Action::Waveform(audio::waveform(&path, || false).map(Arc::new)));
    let _ = app.update_media(id, Action::Seek(0.5));
    assert_eq!(app.media_mut(id).unwrap().position, Duration::from_millis(500));

    app.prefs.editor_command = "missing-termroost-test-editor".into();
    crate::run_through(&mut app, Message::Files(FilesMsg::Open(dir.path().join("notes.txt"))));
    assert!(app.error.as_ref().is_some_and(|e| e.contains("missing-termroost-test-editor")));
    assert_eq!(app.shown_doc().unwrap().id, id);
    assert!(app.playback.is_none(), "a failed open leaves the paused song alone");

    // Inspect the request before the next update starts a real sound device.
    let _ = app.update_files(FilesMsg::Open(path));
    assert!(app.playing(id));
    assert_eq!(app.session_files().unwrap().open.len(), 1);
    let _ = app.update_media(id, Action::Toggle);
    assert!(app.playback.is_none());
    let _ = app.update_media(id, Action::Drag(0.8));
    assert_eq!(app.media_mut(id).unwrap().position, Duration::from_millis(500));
    let _ = app.update_media(id, Action::Release);
    assert_eq!(app.media_mut(id).unwrap().position.as_millis(), 800);
    assert!(app.playback.is_none(), "seeking while paused stays paused");
    let _ = app.update_media(id, Action::Stop);
    assert_eq!(app.media_mut(id).unwrap().position, Duration::ZERO);
    let _ = app.update_media(id, Action::Toggle);
    let _ = app.update(Message::Editor(EditorMsg::Close(id)));
    assert!(app.playback.is_none() && app.shown_doc().is_none());
}

#[test]
fn music_plays_on_in_a_hidden_tab_with_its_speaker_and_one_file_plays_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let first = music(dir.path());
    let second = dir.path().join("second.wav");
    std::fs::copy(&first, &second).unwrap();
    let mut app = app_with_a_project(dir.path(), dir.path());
    let tab = app.active_tab_id().unwrap();
    let _ = app.open_file(first.clone());
    let id = app.shown_doc().unwrap().id;
    let _ = app.update_editor(EditorMsg::MediaLoaded(id, Info::read(&Machine::Local, &first, &Workers::default())));
    // Silent, though it plays on a real sound device.
    let _ = app.update_media(id, Action::Volume(0.0));
    let _ = app.update_files(FilesMsg::Open(first));
    assert!(app.playing(id));
    let speaker = |app: &App| app.sounding().map(|s| (s.doc, s.tab, s.muted));
    assert_eq!(speaker(&app), Some((id, tab, false)));
    shot(&app, "music-player");

    // The terminals, then the settings, take the player's place.
    let _ = app.update(Message::Editor(EditorMsg::Show(None)));
    shot(&app, "music-hidden");
    assert!(app.playing(id) && app.playback.as_ref().unwrap().started());
    assert_eq!(app.media_tick_every(), Some(Duration::from_millis(250)), "only to see it end");
    let _ = app.update(Message::OpenSettings);
    assert!(app.playing(id));
    let _ = app.update(Message::CloseSettings);

    // A click on its speaker mutes it, and moving the volume turns the
    // sound back on.
    let _ = app.update(Message::Editor(EditorMsg::Media(id, Action::Mute)));
    assert_eq!(speaker(&app), Some((id, tab, true)));
    shot(&app, "music-muted");
    let _ = app.update(Message::Editor(EditorMsg::Media(id, Action::Volume(0.0))));
    assert_eq!(speaker(&app), Some((id, tab, false)));
    let _ = app.update(Message::Editor(EditorMsg::Media(id, Action::Mute)));
    assert!(app.playing(id), "muting doesn't stop it");

    // Playing another file stops it where it is.
    let _ = app.update(Message::Files(FilesMsg::Open(second)));
    let other = app.shown_doc().unwrap().id;
    assert_ne!(other, id);
    assert!(app.playing(other) && !app.playing(id));
    assert!(app.sounding().is_none(), "no speaker until it is read");
    assert!(app.media_mut(id).unwrap().muted, "it stays muted");

    // A track that plays stops with its tab.
    let _ = app.update(Message::Editor(EditorMsg::Close(other)));
    assert!(app.playback.is_none());
}

#[test]
fn a_broken_track_returns_to_the_previous_tab() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_a_project(dir.path(), dir.path());
    let text = dir.path().join("song.txt");
    std::fs::write(&text, "notes").unwrap();
    let before = crate::editor::tests::open(&mut app, &text);
    let path = dir.path().join("broken.mp3");
    std::fs::write(&path, b"not a recording").unwrap();
    let _ = app.update(Message::Files(FilesMsg::Open(path.clone())));
    let id = app.shown_doc().unwrap().id;
    let _ = app
        .update(Message::Editor(EditorMsg::MediaLoaded(id, Info::read(&Machine::Local, &path, &Workers::default()))));
    assert!(app.error.as_deref().unwrap().contains("broken.mp3"));
    assert!(app.playback.is_none());
    assert_eq!(app.shown_doc().unwrap().id, before);
}

#[test]
fn the_waveform_can_be_clicked_to_seek() {
    let dir = tempfile::tempdir().unwrap();
    let path = music(dir.path());
    let mut app = app_with_a_project(dir.path(), dir.path());
    let _ = app.open_file(path.clone());
    let id = app.shown_doc().unwrap().id;
    let _ = app.update_editor(EditorMsg::MediaLoaded(id, Info::read(&Machine::Local, &path, &Workers::default())));
    let _ = app.update_media(id, Action::Waveform(audio::waveform(&path, || false).map(Arc::new)));
    let _ = app.update_media(id, Action::Seek(0.25));
    let doc = app.shown_doc().unwrap();
    let fonts = crate::theme::FONTS.iter().map(|font| std::borrow::Cow::Borrowed(*font)).collect();
    let settings = iced::Settings { default_font: crate::theme::UI, fonts, ..iced::Settings::default() };
    let mut ui = iced_test::Simulator::with_size(settings, iced::Size::new(840.0, 450.0), app.view_doc(doc));
    assert!(ui.find("Play").is_ok());
    assert!(ui.find("Stop").is_ok());
    ui.point_at(iced::Point::new(420.0, 150.0));
    ui.simulate(iced_test::simulator::click());
    assert!(ui.into_messages().any(|msg| matches!(msg,
        Message::Editor(EditorMsg::Media(i, Action::Seek(f))) if i == id && (f - 0.5).abs() < 0.01
    )));
}

#[test]
fn video_frames_and_audio_start_at_the_requested_time() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip with spaces.mkv");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x32:rate=30:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let info = Info::read(&Machine::Local, &path, &Workers::default()).unwrap();
    assert_eq!(info.channels, 2);
    let size = info.video.unwrap();
    assert_eq!((size.width, size.height), (64, 32));
    let from = Duration::from_millis(500);
    let cancel = video::Cancel::default();
    let mut pictures = video::Pipe::pictures(&path, from, size, &cancel).unwrap();
    let mut sound = video::Pipe::sound(&path, from, &cancel).unwrap();
    let mut frames = 0;
    while pictures.frame(size).unwrap().is_some() {
        frames += 1;
        assert!(audio::levels(&sound.samples().unwrap(), 2)[0] > 0.01);
    }
    assert_eq!(frames, 15);
    let mut preview = Playback::new(DocId(1), true);
    preview.start(path.clone(), info.clone(), from, 1.0, Workers::default());
    assert!(matches!(next_event(&preview), playback::Event::Preview(_)));

    // Exercise the whole player without requiring a sound device. Treat
    // this clip as silent and start halfway through it.
    let mut app = app_with_a_project(dir.path(), dir.path());
    let _ = app.update(Message::Files(FilesMsg::Open(path)));
    let id = app.shown_doc().unwrap().id;
    let _ = app.media_loaded(id, Info { channels: 0, ..info });
    let _ = app.update(Message::Editor(EditorMsg::Media(id, Action::Seek(0.5))));
    let start = Instant::now();
    let mut renderer = renderer();
    while app.playing(id) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
        let task = app.media_tick();
        if app.media_mut(id).unwrap().uploading.is_some() {
            let _ = app.update(allocate(&mut renderer, task));
        }
    }
    let media = app.media_mut(id).unwrap();
    assert!(media.error.is_none(), "{:?}", media.error);
    assert!(media.picture.is_some());
    assert_eq!(media.position, Duration::from_secs(1));
    assert!(start.elapsed() >= from);
    let _ = app.update(Message::Editor(EditorMsg::Media(id, Action::Toggle)));
    assert!(app.playing(id));
    assert_eq!(app.media_mut(id).unwrap().position, Duration::ZERO, "replay starts over");
    let _ = app.update(Message::Editor(EditorMsg::Show(None)));
    assert!(!app.playing(id), "a video stops once it is off screen");
    let _ = app.update(Message::Editor(EditorMsg::Show(Some(id))));
    let _ = app.update(Message::Editor(EditorMsg::Close(id)));
    assert!(app.playback.is_none() && app.preview.is_none());
}

fn renderer() -> iced::Renderer {
    let backend = std::env::var("ICED_TEST_BACKEND").unwrap_or_else(|_| "tiny-skia".into());
    block_on(iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(16.0), Some(&backend))).unwrap()
}

// Run the same allocation task as the window, with a headless renderer.
fn allocate(renderer: &mut iced::Renderer, task: Task<Message>) -> Message {
    let mut stream = runtime::task::into_stream(task).unwrap();
    let Some(runtime::Action::Image(runtime::image::Action::Allocate(handle, reply))) = block_on(stream.next()) else {
        panic!("expected an image allocation");
    };
    renderer.allocate_image(&handle, move |result| {
        reply.send(result).unwrap();
    });
    // WGPU processes completed uploads during layout in the window.
    let start = Instant::now();
    loop {
        let _ = renderer.measure_image(&handle);
        if let Some(action) = stream.next().now_or_never() {
            let Some(runtime::Action::Output(msg)) = action else { panic!("expected an upload completion") };
            return msg;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn hd_frames_stay_visible_until_the_next_upload_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_a_project(dir.path(), dir.path());
    let _ = app.open_file(dir.path().join("video.mp4"));
    let id = app.shown_doc().unwrap().id;
    let info = Info {
        video: Some(video::Size { width: 1280, height: 720 }),
        duration: Some(Duration::from_secs(5)),
        channels: 0,
        rate: video::RATE,
        copy: None,
    };
    let _ = app.media_loaded(id, info);
    let mut renderer = renderer();
    let frame = |c| image::Handle::from_rgba(1280, 720, vec![c; 1280 * 720 * 4]);
    let upload = app.media_mut(id).unwrap().upload(id, frame(255));
    let _ = app.update(allocate(&mut renderer, upload));
    let visible = |app: &mut App| app.media_mut(id).unwrap().picture.as_ref().unwrap().handle().id();
    let first = visible(&mut app);
    let late = app.media_mut(id).unwrap().upload(id, frame(10));
    assert_eq!(visible(&mut app), first);
    // The previous allocation must still draw on the very first render.
    let picture = app.media_mut(id).unwrap().picture.as_ref().unwrap();
    let bounds = iced::Rectangle::with_size(iced::Size::new(64.0, 36.0));
    renderer.draw_image(image::Image::new(picture.handle().clone()), bounds, bounds);
    let rgba = renderer.screenshot(iced::Size::new(64, 36), 1.0, iced::Color::BLACK);
    assert_eq!(&rgba[4 * (64 * 18 + 32)..][..4], &[255; 4]);
    // A seek supersedes the previous request while its upload is in flight.
    let current = app.media_mut(id).unwrap().upload(id, frame(20));
    let _ = app.update(allocate(&mut renderer, late));
    assert_eq!(visible(&mut app), first);
    let _ = app.update(allocate(&mut renderer, current));
    assert_ne!(visible(&mut app), first);
}

#[test]
fn timeline_keys_and_control_wheel_seek_without_a_release() {
    use iced::{Event, keyboard, mouse};
    let id = DocId(5);
    let mut ui = iced_test::Simulator::new(view::timeline(id, 0.4));
    ui.point_at(iced::Point::new(100.0, 5.0));
    ui.tap_key(keyboard::key::Named::ArrowUp);
    ui.tap_key(keyboard::key::Named::ArrowDown);
    ui.simulate([
        Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL)),
        Event::Mouse(mouse::Event::WheelScrolled { delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 } }),
        Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::empty())),
    ]);
    ui.simulate(iced_test::simulator::click());
    let actions: Vec<_> = ui
        .into_messages()
        .map(|msg| match msg {
            Message::Editor(EditorMsg::Media(_, action)) => action,
            _ => panic!("unexpected slider message"),
        })
        .collect();
    assert!(
        matches!(&actions[..], [Action::Seek(_), Action::Seek(_), Action::Seek(_), Action::Drag(_), Action::Release]),
        "{actions:?}"
    );
}

fn next_event(playback: &Playback) -> playback::Event {
    let start = Instant::now();
    loop {
        if let Some(event) = playback.next() {
            return event;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for playback");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn reopening_rejects_a_changed_sample_rate_or_channel_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = music(dir.path());
    let info = audio::probe(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    for (rate, channels) in [(32000u32, 2u16), (16000, 1)] {
        let mut bytes = original.clone();
        bytes[22..24].copy_from_slice(&channels.to_le_bytes());
        bytes[24..28].copy_from_slice(&rate.to_le_bytes());
        bytes[28..32].copy_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        bytes[32..34].copy_from_slice(&(channels * 2).to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        let mut play = Playback::new(DocId(1), false);
        play.start(path.clone(), info.clone(), Duration::from_millis(100), 0.0, Workers::default());
        match next_event(&play) {
            playback::Event::Failed(e) => assert!(e.contains("changed on disk"), "{e}"),
            _ => panic!("started playing with stale audio metadata"),
        }
    }
}

fn ffmpeg_available() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|tool| Command::new(tool).arg("-version").output().is_ok())
}

// A 24 fps anamorphic picture with just the last frame blue.
fn make_clip(path: &Path, sound: bool) -> Info {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-f", "lavfi", "-i", "color=red:size=90x72:rate=24:duration=1"]);
    if sound {
        cmd.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:a", "pcm_s16le"]);
    }
    cmd.args(["-vf", "drawbox=color=blue:t=fill:enable='eq(n,23)',setsar=64/45", "-c:v", "mpeg4"]);
    assert!(cmd.arg(path).status().unwrap().success());
    Info::read(&Machine::Local, path, &Workers::default()).unwrap()
}

fn assert_last_frame(picture: &image::Handle) {
    let image::Handle::Rgba { width, height, pixels, .. } = picture else { panic!("expected RGBA") };
    assert_eq!((*width, *height), (128, 72), "16:9 picture in square pixels");
    assert!(pixels[2] > 220 && pixels[0] < 30, "expected blue, got {:?}", &pixels[..4]);
}

#[test]
fn end_previews_use_the_last_source_frame_and_display_aspect_ratio() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for name in ["clip.mkv", "clip.mp4"] {
        let path = dir.path().join(name);
        let info = make_clip(&path, false);
        let mut preview = Playback::new(DocId(1), true);
        preview.start(path, info.clone(), info.duration.unwrap(), 0.0, Workers::default());
        match next_event(&preview) {
            playback::Event::Preview(image) => assert_last_frame(&image),
            playback::Event::Failed(e) => panic!("{name}: {e}"),
            _ => panic!("missing end preview"),
        }
    }
}

#[test]
fn the_soundtrack_continues_after_video_eof_and_when_seeking_into_the_tail() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tail.mkv");
    let info = make_clip(&path, true);
    for from in [800, 1500] {
        let mut play = Playback::new(DocId(1), false);
        play.start(path.clone(), info.clone(), Duration::from_millis(from), 0.0, Workers::default());
        let mut heard_tail = false;
        loop {
            match next_event(&play) {
                playback::Event::Frame { position, picture, levels } => {
                    if position >= Duration::from_millis(1500) {
                        assert_last_frame(&picture.unwrap());
                        heard_tail |= position >= Duration::from_millis(1850) && levels[0] > 0.01;
                    }
                }
                playback::Event::End => break,
                playback::Event::Warning(_) => (), // No audio device in CI.
                playback::Event::Failed(e) => panic!("{e}"),
                playback::Event::Preview(_) => panic!("unexpected preview"),
            }
        }
        assert!(heard_tail, "missing soundtrack after seeking to {from} ms");
    }
}

#[test]
fn background_loading_requests_a_paused_preview_when_shown() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("background.mp4");
    let info = make_clip(&path, false);
    let mut app = app_with_a_project(dir.path(), dir.path());
    let _ = app.open_file(path);
    let id = app.shown_doc().unwrap().id;
    let _ = app.update(Message::Editor(EditorMsg::Show(None)));
    let _ = app.update(Message::Editor(EditorMsg::MediaLoaded(id, Ok(info))));
    assert!(app.playback.is_none());
    let _ = app.update(Message::Editor(EditorMsg::Show(Some(id))));
    let preview = app.preview.as_ref().unwrap();
    assert!(preview.preview && !app.playing(id) && app.playback.is_none());
    assert!(matches!(next_event(preview), playback::Event::Preview(_)));
}

#[test]
fn quit_waits_for_readers_and_removes_copies_even_with_queued_results() {
    let dir = tempfile::tempdir().unwrap();
    let source = music(dir.path());
    let mut app = app_with_a_project(dir.path(), dir.path());
    let _ = app.open_file(source.clone());
    let id = app.shown_doc().unwrap().id;
    let workers = app.media_workers.clone();
    let bytes = std::fs::read(&source).unwrap();
    let copy = workers.run(|copies| copies.save(&bytes)).unwrap();
    let info = Info { copy: Some(copy.clone()), ..audio::probe(&copy).unwrap() };
    let _scan = app.media_loaded(id, info);
    // Hold a file open during shutdown just as an active decoder does.
    let (tx, rx) = std::sync::mpsc::channel();
    let queued = copy.clone();
    let reader = std::thread::spawn(move || {
        workers.run(|_| {
            let file = std::fs::File::open(queued.as_ref()).unwrap();
            tx.send(()).unwrap();
            while !workers.cancel.stopped() {
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(file);
            tx.send(()).unwrap();
            Ok(())
        })
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    app.prefs.confirm_quit = false;
    let _ = app.update(Message::CloseRequested);
    assert!(rx.try_recv().is_ok(), "exit did not wait for the reader");
    assert!(!copy.exists() && !copy.parent().unwrap().exists());
    assert!(app.media_workers.run(|copies| copies.save(&bytes)).is_err());
    reader.join().unwrap().unwrap();
}
