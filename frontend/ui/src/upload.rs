use futures_channel::oneshot;
use leptos::prelude::window;
use wasm_bindgen::{closure::Closure, JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{js_sys::Uint8Array, Blob, File, ProgressEvent, XmlHttpRequest};

use crate::{
    document_api::{
        self, part_count, DocumentAction, DocumentResponse, RequestError, UploadFile,
        MAX_FILE_BYTES, PART_BYTES,
    },
    folder_api::TEAM_HEADER,
};

#[derive(Clone, Default)]
pub(crate) struct UploadTarget {
    pub(crate) document: Option<String>,
    pub(crate) resume: Option<String>,
}

pub(crate) async fn upload(
    team_key: &str,
    member_id: &str,
    file: &File,
    target: UploadTarget,
    progress: impl Fn(u64, &str) -> bool + Copy + 'static,
) -> Result<(), RequestError> {
    let size = file.size() as u64;
    if size > MAX_FILE_BYTES {
        return Err(RequestError {
            status: 413,
            message: "The file limit is 1 GB.".into(),
        });
    }
    let count = part_count(size);
    progress(0, "Checking file…");
    let fingerprint = fingerprint(file, count).await?;
    if !progress(0, "Preparing upload…") {
        return Ok(());
    }
    let start = DocumentAction::Start {
        file: UploadFile {
            name: file.name(),
            size,
            media_type: file.type_(),
            fingerprint,
        },
        target: target.document,
        resume: target.resume,
    };
    let DocumentResponse::Upload {
        id,
        completed,
        published,
    } = document_api::send(team_key, member_id, &start).await?
    else {
        return Err(RequestError::unavailable());
    };
    if published {
        return Ok(());
    }
    let length = |number: u32| (size - (u64::from(number) - 1) * PART_BYTES).min(PART_BYTES);
    let mut uploaded = completed.iter().copied().map(length).sum();
    for number in 1..=count {
        if completed.contains(&number) {
            continue;
        }
        if !progress(uploaded, "Uploading…") {
            return Ok(());
        }
        let blob = slice(file, number).map_err(file_error)?;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let DocumentResponse::Part { url, direct } = document_api::send(
                team_key,
                member_id,
                &DocumentAction::SignPart {
                    upload_id: id.clone(),
                    number,
                },
            )
            .await?
            else {
                return Err(RequestError::unavailable());
            };
            let headers = (!direct).then_some(team_key);
            match send_part(&url, headers, &blob, move |loaded| {
                progress(uploaded + loaded, "Uploading…");
            })
            .await
            {
                Ok(()) => break,
                Err(error) if attempts == 1 && error.status != 401 => {
                    if !progress(uploaded, "Retrying part…") {
                        return Ok(());
                    }
                }
                Err(error) => return Err(error),
            }
        }
        uploaded += length(number);
    }
    if !progress(size, "Verifying upload…") {
        return Ok(());
    }
    document_api::send(
        team_key,
        member_id,
        &DocumentAction::Finish { upload_id: id },
    )
    .await?;
    Ok(())
}

fn slice(file: &File, number: u32) -> Result<Blob, JsValue> {
    let start = (u64::from(number) - 1) * PART_BYTES;
    let end = (start + PART_BYTES).min(file.size() as u64);
    file.slice_with_f64_and_f64(start as f64, end as f64)
}

async fn fingerprint(file: &File, count: u32) -> Result<String, RequestError> {
    let crypto = window().crypto().map_err(file_error)?.subtle();
    let mut hashes = Vec::with_capacity(count as usize * 32);
    for number in 1..=count {
        let blob = slice(file, number).map_err(file_error)?;
        let buffer = JsFuture::from(blob.array_buffer())
            .await
            .map_err(file_error)?;
        let hash = crypto
            .digest_with_str_and_js_u8_array("SHA-256", &Uint8Array::new(&buffer))
            .map_err(file_error)?;
        let hash = JsFuture::from(hash).await.map_err(file_error)?;
        hashes.extend(Uint8Array::new(&hash).to_vec());
    }
    let hash = crypto
        .digest_with_str_and_u8_array("SHA-256", &hashes)
        .map_err(file_error)?;
    let hash = JsFuture::from(hash).await.map_err(file_error)?;
    Ok(hex::encode(Uint8Array::new(&hash).to_vec()))
}

async fn send_part(
    url: &str,
    team_key: Option<&str>,
    blob: &Blob,
    progress: impl Fn(u64) + 'static,
) -> Result<(), RequestError> {
    let xhr = XmlHttpRequest::new().map_err(part_error)?;
    xhr.open_with_async("PUT", url, true).map_err(part_error)?;
    xhr.set_timeout(120_000);
    if let Some(team_key) = team_key {
        xhr.set_request_header(TEAM_HEADER, team_key)
            .map_err(part_error)?;
    }
    let (send, done) = oneshot::channel();
    let mut send = Some(send);
    let ended = Closure::<dyn FnMut(ProgressEvent)>::new(move |_| {
        if let Some(send) = send.take() {
            let _ = send.send(());
        }
    });
    let changed = Closure::<dyn FnMut(ProgressEvent)>::new(move |event: ProgressEvent| {
        progress(event.loaded() as u64);
    });
    let upload = xhr.upload().map_err(part_error)?;
    upload.set_onprogress(Some(changed.as_ref().unchecked_ref()));
    xhr.set_onloadend(Some(ended.as_ref().unchecked_ref()));
    let sent = xhr.send_with_opt_blob(Some(blob));
    if sent.is_ok() {
        let _ = done.await;
    }
    upload.set_onprogress(None);
    xhr.set_onloadend(None);
    sent.map_err(part_error)?;
    let status = xhr.status().map_err(part_error)?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(RequestError {
            status: if team_key.is_some() { status } else { 0 },
            message: "Upload interrupted. Select Resume to retry the unfinished parts.".into(),
        })
    }
}

fn file_error(_: JsValue) -> RequestError {
    RequestError {
        status: 0,
        message: "Could not read this file. Select it again.".into(),
    }
}

fn part_error(_: JsValue) -> RequestError {
    RequestError {
        status: 0,
        message: "Could not send this part. Resume the upload to retry.".into(),
    }
}
