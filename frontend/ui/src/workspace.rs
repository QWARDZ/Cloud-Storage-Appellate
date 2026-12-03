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
    Icon,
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
    let viewing_trash = RwSignal::new(false);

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
            <p class="surface-message" role="status">"Opening folder…"</p>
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
                let close_manage = move || {
                    if let Some(menu) = manage.get() {
                        menu.set_open(false);
                    }
                };
                view! {
                    <li class="document-row">
                        <div class="document-info">
                            <span class="file-icon"><Icon name=if zip { "archive" } else { "file-text" }/></span>
                            <strong>{display_name}</strong>
                        </div>
                        <div class="document-metadata">
                            <span class="file-size">{file_size(doc.size)}</span>
                            <span class="file-date">{date(doc.updated_at)}</span>
                        </div>
                        <div class="document-actions">
                            <button type="button" class="button secondary" disabled=action_unavailable
                                title=zip.then_some("Use today’s modified date for files in this ZIP")
                                on:click=move |_| change(DocumentAction::Download {
                                    document_id: download_id.clone(),
                                    zip_timezone_offset: zip.then(|| Date::new_0().get_timezone_offset() as i16),
                                })>
                                <Icon name="download"/> "Download"
                            </button>
                            <details class="file-actions" node_ref=manage>
                                <summary class="button secondary"><Icon name="ellipsis"/> "Manage"</summary>
                                <div class="file-action-menu">
                                    {zip.then(|| view! {
                                        <button type="button" class="button secondary" disabled=action_unavailable on:click=move |_| {
                                            close_manage();
                                            change(DocumentAction::Download {
                                                document_id: current_id.get_value(), zip_timezone_offset: None,
                                            });
                                        }><Icon name="archive"/> "Download original ZIP"</button>
                                    })}
                                    <button type="button" class="button secondary" disabled=action_unavailable on:click=move |_| {
                                        close_manage();
                                        rename_id.set(Some(change_id.clone()));
                                        name.set(original.get_value());
                                    }><Icon name="pencil"/> "Rename"</button>
                                    <FilePicker label="Replace" icon="refresh-cw" disabled=upload_unavailable
                                        on_files=Callback::new(move |files| {
                                            close_manage();
                                            start(files, UploadTarget { document: Some(current_id.get_value()), resume: None });
                                        })
                                    />
                                    <button type="button" class="button secondary" disabled=action_unavailable
                                        on:click=move |_| {
                                            close_manage();
                                            change(DocumentAction::Trash { document_id: trash_id.clone() });
                                        }>
                                        <Icon name="trash"/> "Move to Trash"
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
                                    <input required autofocus maxlength="255" prop:value=name
                                        on:input=move |event| name.set(event_target_value(&event))/>
                                </label>
                                <div class="document-actions">
                                    <button type="submit" class="button primary" disabled=action_unavailable>"Save name"</button>
                                    <button type="button" class="button secondary" on:click=move |_| rename_id.set(None)>"Cancel"</button>
                                </div>
                            </form>
                        </Show>
                    </li>
                }
            }).collect_view();
            let trash_files = data.documents.into_iter().filter_map(|doc| {
                let removed = doc.trashed_at?;
                let icon = if document_api::is_zip(&doc.name) { "archive" } else { "file-text" };
                Some(view! {
                    <li class="document-row">
                        <div class="document-info">
                            <span class="file-icon"><Icon name=icon/></span>
                            <strong>{doc.name}</strong>
                        </div>
                        <div class="document-metadata">
                            <span class="file-size">{file_size(doc.size)}</span>
                            <span class="file-date">{date(removed)}</span>
                        </div>
                        <div class="document-actions">
                            <button type="button" class="button secondary" disabled=action_unavailable
                                on:click=move |_| change(DocumentAction::Restore { document_id: doc.id.clone() })>
                                <Icon name="rotate-ccw"/> "Restore"
                            </button>
                        </div>
                    </li>
                })
            }).collect_view();
            let has_pending = !data.pending.is_empty();
            let pending = data.pending.into_iter().map(|upload| {
                let cancel_id = upload.id.clone();
                let target = StoredValue::new(UploadTarget { document: upload.target, resume: Some(upload.id) });
                view! {
                    <li class="pending-row">
                        <div class="document-info">
                            <span class="file-icon"><Icon name="file-text"/></span>
                            <div>
                                <strong>{upload.name}</strong>
                                <div class="muted">{file_size(upload.size)}</div>
                            </div>
                        </div>
                        <div class="document-actions">
                            <FilePicker label="Resume" icon="rotate-ccw" disabled=upload_unavailable
                                on_files=Callback::new(move |files| start(files, target.get_value()))
                            />
                            <button type="button" class="button secondary" disabled=action_unavailable
                                on:click=move |_| change(DocumentAction::Cancel { upload_id: cancel_id.clone() })>
                                <Icon name="x"/> "Cancel upload"
                            </button>
                        </div>
                    </li>
                }
            }).collect_view();

            view! {
                <section class="member-workspace">
                    <header class="folder-header member-heading">
                        <div class="folder-identity">
                            <span class="icon-tile"><Icon name="folder-open"/></span>
                            <h1>{format!("{}’s folder", data.folder.display_name)}</h1>
                        </div>
                        <button class="button lock-button" type="button" disabled=locking on:click=lock>
                            <Icon name="lock-keyhole"/> "Lock folder"
                        </button>
                    </header>

                    <div class="document-surface">
                        <header class="document-toolbar">
                            <div class="document-controls">
                                <div class="folder-views" role="group" aria-label="Folder view">
                                    <button class="view-button" class:active=move || !viewing_trash.get()
                                        type="button" aria-controls="documents-panel"
                                        aria-pressed=move || (!viewing_trash.get()).to_string()
                                        on:click=move |_| viewing_trash.set(false)>
                                        <Icon name="file-text"/> "Documents"
                                    </button>
                                    <button class="view-button" class:active=viewing_trash
                                        type="button" aria-controls="trash-panel"
                                        aria-pressed=move || viewing_trash.get().to_string()
                                        on:click=move |_| viewing_trash.set(true)>
                                        <Icon name="trash"/> "Trash"
                                    </button>
                                </div>
                                <p class="document-count">{format!("{active} / {MAX_DOCUMENTS} documents")}</p>
                            </div>
                            <div class="upload-area" hidden=viewing_trash
                                on:dragover=move |event: DragEvent| event.prevent_default()
                                on:drop=move |event: DragEvent| {
                                    event.prevent_default();
                                    start(files(event.data_transfer().and_then(|data| data.files())), UploadTarget::default());
                                }
                            >
                                <span class="drop-hint">"Drop files up to 1 GB"</span>
                                <FilePicker label="Upload" icon="upload" multiple=true disabled=upload_unavailable
                                    on_files=Callback::new(move |files| start(files, UploadTarget::default()))
                                />
                            </div>
                        </header>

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
                                        <span class="transfer-status" class:failed=transfer.failed>{transfer.status}</span>
                                    </li>
                                }).collect_view()}
                            </ul>
                        </Show>

                        <section id="documents-panel" aria-label="Documents" hidden=viewing_trash>
                            {has_pending.then(|| view! {
                                <section class="pending-section" aria-labelledby="pending-title">
                                    <h2 id="pending-title">"Pending uploads"</h2>
                                    <p class="muted">{format!("{reserved} document slots reserved. Select the original file to resume.")}</p>
                                    <ul class="document-list" aria-label="Pending uploads">{pending}</ul>
                                </section>
                            })}
                            {(active == 0).then(|| view! {
                                <div class="empty-state">
                                    <span class="icon-tile"><Icon name="file-text"/></span>
                                    <p>"Upload a file to get started."</p>
                                </div>
                            })}
                            {(active > 0).then(|| view! {
                                <div class="document-columns" aria-hidden="true">
                                    <span>"Name"</span>
                                    <span>"Size"</span>
                                    <span>"Date modified"</span>
                                    <span>"Actions"</span>
                                </div>
                            })}
                            <ul class="document-list" aria-label="Documents">{members_files}</ul>
                        </section>

                        <section id="trash-panel" aria-label="Trash" hidden=move || !viewing_trash.get()>
                            {(trashed == 0).then(|| view! {
                                <div class="empty-state">
                                    <span class="icon-tile"><Icon name="trash"/></span>
                                    <p>"Trash is empty."</p>
                                </div>
                            })}
                            {(trashed > 0).then(|| view! {
                                <div class="document-columns" aria-hidden="true">
                                    <span>"Name"</span>
                                    <span>"Size"</span>
                                    <span>"Moved to Trash"</span>
                                    <span>"Actions"</span>
                                </div>
                            })}
                            <ul class="document-list" aria-label="Trash">{trash_files}</ul>
                        </section>
                    </div>
                </section>
            }
        })}
    }
}

#[component]
fn FilePicker(
    label: &'static str,
    icon: &'static str,
    disabled: Signal<bool>,
    on_files: Callback<Vec<File>>,
    #[prop(optional)] multiple: bool,
) -> impl IntoView {
    let input = NodeRef::<Input>::new();
    view! {
        <button type="button" class=if multiple { "button primary upload-button" } else { "button secondary" }
            disabled=disabled on:click=move |_| {
                if let Some(input) = input.get() {
                    input.click();
                }
            }><Icon name=icon/> {label}</button>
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
