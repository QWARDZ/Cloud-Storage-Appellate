pub mod document_api;
pub mod folder_api;
mod upload;
mod workspace;

use folder_api::{FolderAction, FolderView, MemberFolder};
use leptos::ev::{Event, SubmitEvent};
use leptos::html::{Dialog, Input};
use leptos::leptos_dom::helpers::request_animation_frame;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::web_sys::HtmlInputElement;
use leptos_meta::{provide_meta_context, MetaTags, Stylesheet, Title};
use leptos_router::{
    components::{Route, Router, Routes},
    hooks::{use_navigate, use_params_map},
    path, NavigateOptions,
};

pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <meta name="referrer" content="no-referrer"/>
                <AutoReload options=options.clone()/>
                <HydrationScripts options/>
                <MetaTags/>
            </head>
            <body>
                <App/>
            </body>
        </html>
    }
}

#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();

    view! {
        <Stylesheet id="leptos" href="/pkg/bpm-appellete.css"/>
        <Title text="BPM Appellete"/>
        <Router>
            <header class="app-bar">
                <div class="app-bar-inner">
                    <span class="brand-icon"><Icon name="folder-open"/></span>
                    <span class="wordmark">"BPM Appellete"</span>
                </div>
            </header>
            <main class="workspace">
                <Routes fallback=|| view! { <h1>"Open your team link"</h1> }>
                    <Route path=path!("/") view=TeamLink/>
                    <Route path=path!("/team/:key") view=FolderPage/>
                    <Route path=path!("/team/:key/folders/:member_id") view=workspace::MemberWorkspace/>
                </Routes>
            </main>
        </Router>
    }
}

#[component]
pub(crate) fn Icon(name: &'static str) -> impl IntoView {
    view! {
        <span class="icon" aria-hidden="true" style=format!("--icon-url: url(/icons/{name}.svg)")></span>
    }
}

#[component]
fn TeamLink() -> impl IntoView {
    view! { <h1>"Open your team link"</h1> }
}

#[component]
fn FolderPage() -> impl IntoView {
    let params = use_params_map();
    let navigate = StoredValue::new_local(use_navigate());
    let current = RwSignal::new(FolderView::Dashboard);
    let folders = RwSignal::new(Vec::<MemberFolder>::new());
    let search = RwSignal::new(String::new());
    let pin = RwSignal::new(String::new());
    let confirmation = RwSignal::new(String::new());
    let busy = RwSignal::new(true);
    let error = RwSignal::new(None::<String>);
    let dialog = NodeRef::<Dialog>::new();
    let pin_input = NodeRef::<Input>::new();

    let send = move |action| {
        if busy.get_untracked() {
            return;
        }
        let team_key = params.read_untracked().get("key").unwrap_or_default();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match folder_api::send(&team_key, &action).await {
                Ok(next) => {
                    folders.set(next.folders);
                    if let FolderView::Open { folder } = next.view {
                        current.set(FolderView::Dashboard);
                        if !matches!(action, FolderAction::Current) {
                            busy.set(false);
                            navigate.with_value(|navigate| {
                                navigate(
                                    &format!("/team/{team_key}/folders/{}", folder.member_id),
                                    NavigateOptions::default(),
                                );
                            });
                            return;
                        }
                    } else {
                        current.set(next.view);
                    }
                }
                Err(message) => error.set(Some(message)),
            }
            pin.set(String::new());
            confirmation.set(String::new());
            busy.set(false);
        });
    };
    Effect::new(move |_| {
        busy.set(false);
        send(FolderAction::Current);
    });

    let setting_pin = move || matches!(*current.read(), FolderView::SetPin { .. });
    let starter = move || matches!(*current.read(), FolderView::EnterPin { starter: true, .. });
    let pin_length = move || if starter() { 4 } else { 6 };
    let modal_open = move || {
        matches!(
            *current.read(),
            FolderView::EnterPin { .. } | FolderView::SetPin { .. }
        )
    };
    let modal_name = move || match &*current.read() {
        FolderView::EnterPin { folder, .. } | FolderView::SetPin { folder } => {
            folder.display_name.clone()
        }
        _ => String::new(),
    };
    let visible_folders = Memo::new(move |_| {
        let query = search_key(&search.read());
        folders
            .read()
            .iter()
            .filter(|folder| search_key(&folder.display_name).contains(query.as_str()))
            .cloned()
            .collect::<Vec<_>>()
    });

    Effect::new(move |_| {
        let should_open = modal_open();
        let in_progress = busy.get();
        if let Some(dialog) = dialog.get() {
            if should_open && !in_progress {
                if !dialog.open() {
                    let _ = dialog.show_modal();
                }
                if let Some(input) = pin_input.get() {
                    request_animation_frame(move || {
                        let _ = input.focus();
                    });
                }
            } else if !should_open && dialog.open() {
                dialog.close();
            }
        }
    });

    let submit_pin = move |event: SubmitEvent| {
        event.prevent_default();
        let pin = pin.get_untracked();
        let action = match &*current.read_untracked() {
            FolderView::SetPin { .. } => FolderAction::Setup {
                pin,
                confirmation: confirmation.get_untracked(),
            },
            FolderView::EnterPin { folder, .. } => FolderAction::Unlock {
                member_id: folder.member_id.clone(),
                pin,
            },
            _ => return,
        };
        send(action);
    };

    view! {
        <div class="dashboard" aria-busy=busy>
            <header class="folder-header dashboard-heading">
                <h1>"Team folders"</h1>
                <div class="search-control">
                    <label class="visually-hidden" for="folder-search">"Search folders"</label>
                    <Icon name="search"/>
                    <input
                        id="folder-search"
                        type="search"
                        placeholder="Search folders"
                        autocomplete="off"
                        prop:value=search
                        on:input=move |event| search.set(event_target_value(&event))
                    />
                </div>
            </header>

            <Show when=move || busy.get() && folders.read().is_empty()>
                <p class="surface-message" role="status">"Loading folders…"</p>
            </Show>
            <Show when=move || !folders.read().is_empty() && visible_folders.read().is_empty()>
                <p class="surface-message" role="status">"No folders match your search."</p>
            </Show>
            <ul class="folder-grid" aria-label="Member folders" hidden=move || visible_folders.read().is_empty()>
                <For
                    each=move || visible_folders.get()
                    key=|folder| folder.member_id.clone()
                    children=move |folder| {
                        let member_id = folder.member_id;
                        view! {
                            <li>
                                <button
                                    class="folder-tile"
                                    type="button"
                                    aria-disabled=move || busy.get().to_string()
                                    on:click=move |_| send(FolderAction::Select {
                                        member_id: member_id.clone(),
                                    })
                                >
                                    <span class="icon-tile"><Icon name="folder"/></span>
                                    <span class="folder-name">{folder.display_name}</span>
                                    <span class="folder-chevron"><Icon name="chevron-right"/></span>
                                </button>
                            </li>
                        }
                    }
                />
            </ul>
            <Show when=move || !modal_open()>
                {move || error.get().map(|message| view! { <p class="error" role="alert">{message}</p> })}
            </Show>

            <dialog
                node_ref=dialog
                class="pin-dialog"
                aria-labelledby="pin-title"
                aria-describedby="pin-folder"
                on:cancel=move |event: Event| {
                    event.prevent_default();
                    send(FolderAction::Lock);
                }
            >
                <header class="pin-heading">
                    <span class="icon-tile"><Icon name="lock-keyhole"/></span>
                    <div>
                        <h2 id="pin-title">
                            {move || if setting_pin() { "Change your PIN" } else if starter() { "Confirm starter PIN" } else { "Unlock folder" }}
                        </h2>
                        <p id="pin-folder" class="pin-folder">{modal_name}</p>
                    </div>
                </header>
                <form on:submit=submit_pin>
                    <label for="pin">
                        {move || if setting_pin() { "New six-digit PIN" } else if starter() { "Starter PIN" } else { "Six-digit PIN" }}
                    </label>
                    <input
                        id="pin"
                        node_ref=pin_input
                        name="pin"
                        type="password"
                        inputmode="numeric"
                        autocomplete=move || if setting_pin() { "new-password" } else { "current-password" }
                        maxlength=pin_length
                        pattern=move || if starter() { "[0-9]{4}" } else { "[0-9]{6}" }
                        autofocus
                        required
                        disabled=busy
                        prop:value=pin
                        on:input=move |event| pin.set(numeric_pin(event, pin_length()))
                    />
                    <Show when=setting_pin>
                        <label for="confirm-pin">"Confirm PIN"</label>
                        <input
                            id="confirm-pin"
                            name="confirm-pin"
                            type="password"
                            inputmode="numeric"
                            autocomplete="new-password"
                            maxlength="6"
                            pattern="[0-9]{6}"
                            required
                            disabled=busy
                            prop:value=confirmation
                            on:input=move |event| confirmation.set(numeric_pin(event, 6))
                        />
                    </Show>
                    {move || error.get().map(|message| view! { <p class="error" role="alert">{message}</p> })}
                    <div class="modal-actions">
                        <button type="button" class="button secondary" disabled=busy on:click=move |_| send(FolderAction::Lock)>
                            "Cancel"
                        </button>
                        <button type="submit" class="button primary" disabled=busy>
                            {move || if setting_pin() { "Save PIN" } else if starter() { "Continue" } else { "Unlock folder" }}
                        </button>
                    </div>
                </form>
            </dialog>
        </div>
    }
}

fn search_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn numeric_pin(event: Event, length: usize) -> String {
    let input = event_target::<HtmlInputElement>(&event);
    let typed = input.value();
    let digits: String = typed
        .bytes()
        .filter(u8::is_ascii_digit)
        .take(length)
        .map(char::from)
        .collect();
    if typed != digits {
        input.set_value(&digits);
    }
    digits
}
