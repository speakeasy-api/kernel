//! UIKit owns the sheet. A one-shot channel returns the selection to the
//! requesting entity without retaining a window or borrowing a GPUI context.
use async_channel::{Receiver, Sender};
use std::ffi::{CStr, c_char, c_void};

#[repr(C)]
struct File {
    name: *const c_char,
    mime: *const c_char,
    bytes: *const u8,
    length: usize,
}

pub(super) struct Media {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

type Selection = Result<(Option<String>, Vec<Media>), String>;
type Completion =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const File, usize);
unsafe extern "C" {
    fn kernel_present(
        scan: bool,
        from_photo: bool,
        images: bool,
        audio: bool,
        limit: usize,
        context: *mut c_void,
        callback: Completion,
    );
}

// Bridge.m invokes this once, keeping the strings and NSData buffers alive
// until we return. The receiver may already have been dropped on navigation.
unsafe extern "C" fn complete(
    context: *mut c_void,
    error: *const c_char,
    code: *const c_char,
    files: *const File,
    count: usize,
) {
    let sender = unsafe { Box::from_raw(context.cast::<Sender<Selection>>()) };
    let string = |p: *const c_char| {
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    };
    let selection = (|| {
        if let Some(error) = string(error) {
            return Err(error);
        }
        let mut media = Vec::new();
        for i in 0..count {
            let file = unsafe { &*files.add(i) };
            if file.bytes.is_null() || file.length == 0 {
                return Err("The selected file is empty.".into());
            }
            media.push(Media {
                name: string(file.name).unwrap_or_else(|| "Attachment".into()),
                mime: string(file.mime).unwrap_or_default(),
                bytes: unsafe { std::slice::from_raw_parts(file.bytes, file.length) }.to_vec(),
            });
        }
        Ok((string(code), media))
    })();
    let _ = sender.try_send(selection);
}

fn present(photo: Option<bool>, images: bool, audio: bool, limit: usize) -> Receiver<Selection> {
    let (tx, rx) = async_channel::bounded::<Selection>(1);
    // Ownership of the boxed sender transfers to complete, even on cancellation.
    unsafe {
        kernel_present(
            photo.is_some(),
            photo.unwrap_or_default(),
            images,
            audio,
            limit,
            Box::into_raw(Box::new(tx)).cast(),
            complete,
        );
    }
    rx
}

pub(super) async fn scan(from_photo: bool) -> Result<Option<String>, String> {
    let result = present(Some(from_photo), false, false, 0)
        .recv()
        .await
        .map_err(|e| e.to_string())?;
    result.map(|(code, _)| code)
}

pub(super) async fn attach(images: bool, audio: bool, limit: usize) -> Result<Vec<Media>, String> {
    let result = present(None, images, audio, limit)
        .recv()
        .await
        .map_err(|e| e.to_string())?;
    result.map(|(_, media)| media)
}
