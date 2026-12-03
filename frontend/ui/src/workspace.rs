use leptos::{
    ev::{DragEvent, Event, SubmitEvent},
    html::{Details, Input},
    prelude::*,
    task::spawn_local,
};
use leptos_router::{
    hooks::{use_navigate, use_params_map},
    NavigateOptions,
};
use wasm_bindgen::JsCast;
use web_sys::{
    js_sys::{Date, Object},
    File, FileList, HtmlAnchorElement, HtmlInputElement,
};

use crate::{
    document_api::{
        self, DocumentAction, DocumentResponse, RequestError, WorkspaceInfo, MAX_DOCUMENTS,
    },
    folder_api::{self, FolderAction},
    upload::{self, UploadTarget},
};

#[derive(Clone)]
struct Transfer {
    name: String,
    size: u64,
    sent: u64,
    status: String,
    failed: bool,
}

#[component]
pub(crate) fn MemberWorkspace() -> impl IntoView {
    let params = use_params_map();
    let key = params.read_untracked().get("key").unwrap_or_default();
    let member_id = params.read_untracked().get("member_id").unwrap_or_default();
    let route = StoredValue::new((key, member_id));
    let navigate = StoredValue::new_local(use_navigate());
    let workspace = RwSignal::new(None::<WorkspaceInfo>);
    let error = RwSignal::new(None::<String>);
    let listings = RwSignal::new(0_u64);
    let mutating = RwSignal::new(false);
    let locking = RwSignal::new(false);
    let uploading = RwSignal::new(false);
    let transfers = RwSignal::new(Vec::<Transfer>::new());
    let rename_id = RwSignal::new(None::<String>);
    let name = RwSignal::new(String::new());

    let leave = move || {
        if workspace.try_set(None).is_none() {
            let (key, _) = route.get_value();
            navigate.with_value(|navigate| {
                navigate(
                    &format!("/team/{key}"),
                    NavigateOptions {
                        replace: true,
                        ..Default::default()
                    },
                )
            });
        }
    };
    let report = move |failure: RequestError| {
        if failure.status == 401 {
            leave();
        } else {
            error.try_set(Some(failure.message));
        }
    };
    let refresh = move || {
        listings.try_update(|revision| *revision += 1);
    };
    Effect::new(move |_| {
        let revision = listings.get();
        let (key, member_id) = route.get_value();
        spawn_local(async move {
            let response = document_api::send(&key, &member_id, &DocumentAction::List).await;
            if listings.try_get_untracked() != Some(revision) {
                return;
            }
            match response {
                Ok(DocumentResponse::Workspace { workspace: data }) => {
                    workspace.try_set(Some(data));
                }
                Ok(_) => report(RequestError::unavailable()),
                Err(failure) => report(failure),
            }
        });
    });

    let lock = move |_| {
        if locking.get_untracked() {
            return;
        }
        locking.set(true);
        error.set(None);
        let (key, _) = route.get_value();
        spawn_local(async move {
            match folder_api::send(&key, &FolderAction::Lock).await {
                Ok(_) => leave(),
                Err(message) => {
                    error.try_set(Some(message));
                }
            }
            locking.try_set(false);
        });
    };

    let change = move |action| {
        if mutating.get_untracked() || locking.get_untracked() {
            return;
        }
        let was_rename = matches!(action, DocumentAction::Rename { .. });
        let dated_zip = matches!(
            action,
            DocumentAction::Download {
                zip_timezone_offset: Some(_),
                ..
            }
        );
        mutating.set(true);
        error.set(None);
        let (key, member_id) = route.get_value();
        spawn_local(async move {
            match document_api::send(&key, &member_id, &action).await {
                Ok(DocumentResponse::Download { url }) => download(&url, dated_zip),
                Ok(_) => {
                    if was_rename {
                        rename_id.try_set(None);
                    }
                    refresh();
                }
                Err(failure) => report(failure),
            }
            mutating.try_set(false);
        });
    };

    let start = move |files: Vec<File>, target: UploadTarget| {
        if files.is_empty() || uploading.get_untracked() || locking.get_untracked() {
            return;
        }
        uploading.set(true);
        error.set(None);
        transfers.set(
            files
                .iter()
                .map(|file| Transfer {
                    name: file.name(),
                    size: file.size() as u64,
                    sent: 0,
                    status: "Queued".into(),
                    failed: false,
                })
                .collect(),
        );
        let (key, member_id) = route.get_value();
        spawn_local(async move {
            for (index, file) in files.into_iter().enumerate() {
                if uploading.try_get_untracked().is_none() {
                    break;
                }
                let progress = move |sent, status: &str| {
                    transfers
                        .try_update(|items| {
                            items[index].sent = sent;
                            if items[index].status != status {
                                items[index].status = status.to_string();
                            }
                        })
                        .is_some()
                };
                match upload::upload(&key, &member_id, &file, target.clone(), progress).await {
                    Ok(()) => {
                        progress(file.size() as u64, "Uploaded");
                    }
                    Err(failure) if failure.status == 401 => {
                        report(failure);
                        break;
                    }
                    Err(failure) => {
                        transfers.try_update(|items| {
                            items[index].status = failure.message;
                            items[index].failed = true;
                        });
                    }
                }
                refresh();
            }
            uploading.try_set(false);
        });
    };

    let upload_unavailable = Signal::derive(move || uploading.get() || locking.get());
    let action_unavailable = move || mutating.get() || locking.get();

    view! {
        <Show when=move || workspace.read().is_none() && error.read().is_none()>
            <p role="status">"Opening folder…"</p>
        </Show>
        {move || error.get().map(|message| view! { <p class="error" role="alert">{message}</p> })}
        {move || workspace.get().map(|data| {
            let active = data.documents.iter().filter(|doc| doc.trashed_at.is_none()).count();
            let trashed = data.documents.len() - active;
            let reserved = data.pending.iter().filter(|upload| upload.target.is_none()).count();
            let members_files = data.documents.iter().filter(|doc| doc.trashed_at.is_none()).cloned().map(|doc| {
                let download_id = doc.id.clone();
                let change_id = doc.id.clone();
                let display_name = doc.name.clone();
                let zip = document_api::is_zip(&doc.name);
                let trash_id = doc.id.clone();
                let current_id = StoredValue::new(doc.id.clone());
                let original = StoredValue::new(doc.name);
                let manage = NodeRef::<Details>::new();
                view! {
                    <li class="document-row">
                        <div class="document-info">
                            <strong>{display_name}</strong>
                            <span class="muted">{format!("{} · {}", file_size(doc.size), date(doc.updated_at))}</span>
                        </div>
                        <div class="document-actions">
                            <button type="button" class="secondary" disabled=action_unavailable
                                title=zip.then_some("Use today’s modified date for files in this ZIP")
                                on:click=move |_| change(DocumentAction::Download {
                                    document_id: download_id.clone(),
                                    zip_timezone_offset: zip.then(|| Date::new_0().get_timezone_offset() as i16),
                                })>
                                "Download"
                            </button>
                            <details class="file-actions" node_ref=manage>
                                <summary>"Manage"</summary>
                                <div class="file-action-menu">
                                    {zip.then(|| view! {
                                        <button type="button" class="secondary" disabled=action_unavailable on:click=move |_| {
                                            if let Some(menu) = manage.get() {
                                                menu.set_open(false);
                                            }
                                            change(DocumentAction::Download {
                                                document_id: current_id.get_value(), zip_timezone_offset: None,
                                            });
                                        }>"Download original ZIP"</button>
                                    })}
                                    <button type="button" class="secondary" disabled=action_unavailable on:click=move |_| {
                                        if let Some(menu) = manage.get() {
                                            menu.set_open(false);
                                        }
                                        rename_id.set(Some(change_id.clone()));
                                        name.set(original.get_value());
                                    }>"Rename"</button>
                                    <FilePicker label="Replace" disabled=upload_unavailable
                                        on_files=Callback::new(move |files| start(files, UploadTarget {
                                            document: Some(current_id.get_value()), resume: None,
                                        }))
                                    />
                                    <button type="button" class="secondary" disabled=action_unavailable
                                        on:click=move |_| change(DocumentAction::Trash { document_id: trash_id.clone() })>
                                        "Move to Trash"
                                    </button>
                                </div>
                            </details>
                        </div>
                        <Show when=move || rename_id.with(|id| id.as_ref() == Some(&current_id.get_value()))>
                            <form class="rename-form" on:submit=move |event: SubmitEvent| {
                                event.prevent_default();
                                change(DocumentAction::Rename { document_id: current_id.get_value(), name: name.get_untracked() });
                            }>
                                <label>
                                    "File name"
                                    <input required maxlength="255" prop:value=name
                                        on:input=move |event| name.set(event_target_value(&event))/>
                                </label>
                                <div class="document-actions">
                                    <button type="submit" disabled=action_unavailable>"Save name"</button>
                                    <button type="button" class="secondary" on:click=move |_| rename_id.set(None)>"Cancel"</button>
                                </div>
                            </form>
                        </Show>
                    </li>
                }
            }).collect_view();
            let trash_files = data.documents.into_iter().filter(|doc| doc.trashed_at.is_some()).map(|doc| {
                view! {
                    <li class="document-row">
                        <div class="document-info">
                            <strong>{doc.name}</strong>
                            <span class="muted">{file_size(doc.size)}</span>
                        </div>
                        <button type="button" class="secondary" disabled=action_unavailable
                            on:click=move |_| change(DocumentAction::Restore { document_id: doc.id.clone() })>
                            "Restore"
                        </button>
                    </li>
                }
            }).collect_view();
            let has_pending = !data.pending.is_empty();
            let pending = data.pending.into_iter().map(|upload| {
                let cancel_id = upload.id.clone();
                let target = StoredValue::new(UploadTarget { document: upload.target, resume: Some(upload.id) });
                view! {
                    <li class="document-row">
                        <div class="document-info">
                            <strong>{upload.name}</strong>
                            <span class="muted">{file_size(upload.size)}</span>
                        </div>
                        <div class="document-actions">
                            <FilePicker label="Resume" disabled=upload_unavailable
                                on_files=Callback::new(move |files| start(files, target.get_value()))
                            />
                            <button type="button" class="secondary" disabled=action_unavailable
                                on:click=move |_| change(DocumentAction::Cancel { upload_id: cancel_id.clone() })>
                                "Cancel upload"
                            </button>
                        </div>
                    </li>
                }
            }).collect_view();

            view! {
                <section class="member-workspace">
                    <header class="member-heading">
                        <div>
                            <h1>{format!("{}’s folder", data.folder.display_name)}</h1>
                            <p class="document-count" aria-label="Active documents">{format!("{active} / {MAX_DOCUMENTS} documents")}</p>
                        </div>
                        <button class="secondary" type="button" disabled=locking on:click=lock>"Lock folder"</button>
                    </header>

                    <div class="upload-area"
                        on:dragover=move |event: DragEvent| event.prevent_default()
                        on:drop=move |event: DragEvent| {
                            event.prevent_default();
                            start(files(event.data_transfer().and_then(|data| data.files())), UploadTarget::default());
                        }
                    >
                        <FilePicker label="Upload" multiple=true disabled=upload_unavailable
                            on_files=Callback::new(move |files| start(files, UploadTarget::default()))
                        />
                        <span class="muted">"Drop files here or choose files up to 1 GB each."</span>
                    </div>

                    <Show when=move || !transfers.read().is_empty()>
                        <ul class="transfer-list" aria-label="Upload progress">
                            {move || transfers.get().into_iter().map(|transfer| view! {
                                <li class="transfer-line">
                                    <strong>{transfer.name.clone()}</strong>
                                    <progress
                                        max=transfer.size.max(1).to_string()
                                        value=transfer.sent.to_string()
                                        aria-label=format!("Upload progress for {}", transfer.name)
                                    ></progress>
                                    <span class:error=transfer.failed>{transfer.status}</span>
                                </li>
                            }).collect_view()}
                        </ul>
                    </Show>

                    <section class="file-section" aria-labelledby="documents-title">
                        <h2 id="documents-title">"Documents"</h2>
                        {(active == 0).then(|| view! { <p class="muted">"Upload a file to get started."</p> })}
                        <ul class="document-list" aria-label="Documents">{members_files}</ul>
                    </section>

                    {has_pending.then(|| view! {
                        <section class="file-section" aria-labelledby="pending-title">
                            <h2 id="pending-title">"Pending uploads"</h2>
                            <p class="muted">{format!("{reserved} document slots reserved. Select the original file to resume.")}</p>
                            <ul class="document-list" aria-label="Pending uploads">{pending}</ul>
                        </section>
                    })}

                    <details class="file-section trash">
                        <summary>{format!("Trash ({trashed})")}</summary>
                        <ul class="document-list" aria-label="Trash">{trash_files}</ul>
                    </details>
                </section>
            }
        })}
    }
}

#[component]
fn FilePicker(
    label: &'static str,
    disabled: Signal<bool>,
    on_files: Callback<Vec<File>>,
    #[prop(optional)] multiple: bool,
) -> impl IntoView {
    let input = NodeRef::<Input>::new();
    view! {
        <button type="button" class=if multiple { "upload-button" } else { "secondary" }
            disabled=disabled on:click=move |_| {
                if let Some(input) = input.get() {
                    input.click();
                }
            }>{label}</button>
        <input type="file" aria-label=label hidden multiple=multiple node_ref=input
            on:change=move |event: Event| {
                let input = event_target::<HtmlInputElement>(&event);
                let chosen = files(input.files());
                input.set_value("");
                on_files.run(chosen);
            }
        />
    }
}

fn files(list: Option<FileList>) -> Vec<File> {
    list.map(|list| {
        (0..list.length())
            .filter_map(|index| list.get(index))
            .collect()
    })
    .unwrap_or_default()
}

fn download(url: &str, dated_zip: bool) {
    if let Ok(element) = document().create_element("a") {
        if let Ok(anchor) = element.dyn_into::<HtmlAnchorElement>() {
            anchor.set_href(url);
            anchor.set_rel("noreferrer");
            if dated_zip {
                anchor.set_target("_blank");
            } else {
                anchor.set_download("");
            }
            anchor.click();
        }
    }
}

fn date(timestamp: i64) -> String {
    Date::new(&((timestamp as f64 * 1000.0).into()))
        .to_locale_date_string("en-SG", &Object::new())
        .into()
}

fn file_size(bytes: i64) -> String {
    if bytes < 1000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} KB", bytes as f64 / 1000.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}
