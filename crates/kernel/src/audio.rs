//! Playback belongs to the window, not to a mounted transcript row.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::component::tooltip::Tooltip;
use rodio::{Decoder, OutputStream, Sink};
use std::{
    fs::File,
    io::{BufReader, Cursor},
    sync::{Arc, mpsc},
};

#[derive(Clone, PartialEq)]
pub(super) enum Source {
    Path(String),
    Inline(Arc<str>),
}

pub(super) struct Track {
    key: String,
    source: Source,
    request: Uuid,
    output: Option<Output>,
}

struct Output {
    sink: Sink,
    // Dropping the sender releases the device on its owning thread.
    _device: mpsc::Sender<()>,
}

impl Track {
    pub(super) fn playing_in(&self, key: &str) -> bool {
        self.key == key && self.playing()
    }

    fn toggle(&self) {
        if let Some(output) = &self.output {
            if output.sink.is_paused() {
                output.sink.play();
            } else {
                output.sink.pause();
            }
        }
    }

    fn playing(&self) -> bool {
        self.output
            .as_ref()
            .is_some_and(|o| !o.sink.is_paused() && !o.sink.empty())
    }
}

enum Input {
    Local(String),
    Inline(Arc<str>),
    Remote(Value),
}

fn decode(input: Input) -> Result<Box<dyn rodio::Source<Item = i16> + Send>, String> {
    let encoded = match &input {
        Input::Local(path) => {
            let file = File::open(path).map_err(|e| e.to_string())?;
            if !file.metadata().map_err(|e| e.to_string())?.is_file() {
                return Err("Expected an audio file".into());
            }
            let decoder = Decoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
            return Ok(Box::new(decoder));
        }
        Input::Inline(uri) => uri.split_once(',').map(|(_, data)| data),
        Input::Remote(media) => media["data"].as_str(),
    }
    .ok_or("Missing audio data")?;
    let bytes = STANDARD.decode(encoded).map_err(|e| e.to_string())?;
    let decoder = Decoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    Ok(Box::new(decoder))
}

impl Kernel {
    pub(super) fn audio_tick(&mut self, cx: &mut Context<Self>) {
        let Some(track) = &self.audio else { return };
        if self.catalog.get(&track.key).is_none_or(|e| e.archived)
            || track.output.as_ref().is_some_and(|o| o.sink.empty())
        {
            self.audio = None;
            cx.notify();
        } else if self.tick.is_multiple_of(2)
            && track.playing()
            && self.active() == Some(&track.key)
        {
            cx.notify();
        }
    }

    fn toggle_audio(&mut self, key: &str, source: Source, cx: &mut Context<Self>) {
        let Some(entry) = self.catalog.get(key) else {
            return;
        };
        cx.notify();
        if let Some(track) = &self.audio
            && track.key == key
            && track.source == source
        {
            match &track.output {
                None => {
                    self.audio = None;
                    return;
                }
                Some(o) if !o.sink.empty() => {
                    track.toggle();
                    return;
                }
                _ => {}
            }
        }
        let request = Uuid::new_v4();
        self.audio = Some(Track {
            key: key.to_owned(),
            source: source.clone(),
            request,
            output: None,
        });
        match source {
            Source::Inline(uri) => self.start_audio(request, Input::Inline(uri), cx),
            Source::Path(path) if cfg!(desktop) && entry.host.is_empty() => {
                self.start_audio(request, Input::Local(path), cx)
            }
            Source::Path(path) => self.call(
                &entry.host,
                "acp_read_media",
                json!({"path":path}),
                move |app, result, _, cx| {
                    if app.audio.as_ref().is_none_or(|t| t.request != request) {
                        return;
                    }
                    match result {
                        Ok(media) => app.start_audio(request, Input::Remote(media), cx),
                        Err(e) => app.audio_error(e, cx),
                    }
                },
            ),
        }
    }

    fn audio_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.audio = None;
        self.error = Some(format!("Could not play audio: {error}"));
        cx.notify();
    }

    fn start_audio(&mut self, request: Uuid, input: Input, cx: &mut Context<Self>) {
        // The output stream isn't Send. Open and retain it off the UI thread,
        // handing GPUI only a paused sink so stale requests never make sound.
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let open = || -> Result<_, String> {
                let decoder = decode(input)?;
                let (stream, handle) = OutputStream::try_default().map_err(|e| e.to_string())?;
                let sink = Sink::try_new(&handle).map_err(|e| e.to_string())?;
                sink.pause();
                sink.append(decoder);
                Ok((stream, sink))
            };
            match open() {
                Ok((_stream, sink)) => {
                    let (device, done) = mpsc::channel();
                    if tx
                        .send_blocking(Ok(Output {
                            sink,
                            _device: device,
                        }))
                        .is_ok()
                    {
                        let _ = done.recv();
                    }
                }
                Err(e) => {
                    let _ = tx.send_blocking(Err(e));
                }
            }
        });
        cx.spawn(async move |app, cx| {
            let result = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Audio device unavailable".into()));
            let _ = app.update(cx, |app, cx| {
                let Some(track) = app.audio.as_mut().filter(|t| t.request == request) else {
                    return;
                };
                match result {
                    Ok(output) => {
                        output.sink.play();
                        track.output = Some(output);
                        cx.notify();
                    }
                    Err(e) => app.audio_error(e, cx),
                }
            });
        })
        .detach();
    }
}

#[derive(IntoElement)]
pub(super) struct Button {
    pub owner: WeakEntity<Timeline>,
    pub source: Source,
}

pub(super) fn color() -> u32 {
    if is_light() { 0x6a4bb5 } else { 0xb9a9ec }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some((app, key, source)) = self
            .owner
            .read_with(cx, |view, _| {
                let (app, key) = view.audio.clone()?;
                let source = match self.source {
                    Source::Path(path) => Source::Path(file_links::resolve(&view.cwd, &path)?),
                    inline => inline,
                };
                Some((app, key, source))
            })
            .ok()
            .flatten()
        else {
            return div().into_any_element();
        };
        let (icon, time) = app
            .read_with(cx, |app, _| {
                let Some(track) = app
                    .audio
                    .as_ref()
                    .filter(|t| t.key == key && t.source == source)
                else {
                    return ("play", None);
                };
                let Some(output) = &track.output else {
                    return ("loading", None);
                };
                let secs = output.sink.get_pos().as_secs();
                (
                    if track.playing() { "pause" } else { "play" },
                    Some(format!("{}:{:02}", secs / 60, secs % 60)),
                )
            })
            .unwrap_or(("play", None));
        let hint = match icon {
            "pause" => "Pause audio",
            "loading" => "Cancel loading",
            _ => "Play audio",
        };
        row()
            .id("audio-toggle")
            .tooltip(move |w, cx| Tooltip::new(hint).build(w, cx))
            .h(px(20.))
            .px(px(3.))
            .gap(px(3.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(color()).opacity(0.15)))
            .child(content::file_icon(icon, color()))
            .when_some(time, |row, time| {
                row.child(
                    mono()
                        .text_size(scaled(11.))
                        .text_color(rgb(color()))
                        .child(time),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = app.update(cx, |app, cx| app.toggle_audio(&key, source.clone(), cx));
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A PCM WAV containing a single silent sample. No output device required.
    const WAV: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0";

    #[::core::prelude::v1::test]
    fn decodes_remote_and_embedded_audio() {
        let data = STANDARD.encode(WAV);
        let uri = format!("data:audio/wav;base64,{data}");
        for input in [
            Input::Remote(json!({"data":data})),
            Input::Inline(uri.into()),
        ] {
            assert_eq!(decode(input).unwrap().collect::<Vec<_>>(), [0]);
        }
        assert!(decode(Input::Remote(json!({"data":"AQID"}))).is_err());
    }

    #[cfg(desktop)]
    #[::core::prelude::v1::test]
    fn streams_local_files_and_rejects_invalid_audio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.wav");
        let local = || Input::Local(path.to_string_lossy().into_owned());
        std::fs::write(&path, WAV).unwrap();
        assert_eq!(decode(local()).unwrap().next(), Some(0));
        std::fs::write(&path, b"invalid").unwrap();
        assert!(decode(local()).is_err());
    }

    #[::core::prelude::v1::test]
    fn indicator_follows_the_source_session_until_pause_or_completion() {
        let mut track = Track {
            key: "source".into(),
            source: Source::Path("/track.wav".into()),
            request: Uuid::new_v4(),
            output: None,
        };
        assert!(!track.playing_in("source"));
        let (sink, mut samples) = Sink::new_idle();
        sink.append(decode(Input::Remote(json!({"data":STANDARD.encode(WAV)}))).unwrap());
        let (device, done) = mpsc::channel();
        track.output = Some(Output {
            sink,
            _device: device,
        });
        assert!(track.playing_in("source"));
        assert!(!track.playing_in("other"));
        track.toggle();
        assert!(!track.playing_in("source"));
        track.toggle();
        assert!(track.playing_in("source"));
        samples.by_ref().take(1024).for_each(drop);
        assert!(!track.playing_in("source"));
        drop(track);
        assert!(done.recv().is_err());
    }
}
