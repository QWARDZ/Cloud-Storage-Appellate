use serde::{Deserialize, Serialize};

use crate::folder_api::{FolderError, MemberFolder, TEAM_HEADER};

pub const MAX_DOCUMENTS: i64 = 1_000;
pub const MAX_FILE_BYTES: u64 = 1_000_000_000;
pub const PART_BYTES: u64 = 8 * 1024 * 1024;

pub fn part_count(size: u64) -> u32 {
    size.div_ceil(PART_BYTES).max(1) as u32
}

pub fn is_zip(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("zip"))
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DocumentAction {
    List,
    Start {
        file: UploadFile,
        target: Option<String>,
        resume: Option<String>,
    },
    SignPart {
        upload_id: String,
        number: u32,
    },
    Finish {
        upload_id: String,
    },
    Cancel {
        upload_id: String,
    },
    Download {
        document_id: String,
        zip_timezone_offset: Option<i16>,
    },
    Rename {
        document_id: String,
        name: String,
    },
    Trash {
        document_id: String,
    },
    Restore {
        document_id: String,
    },
}

#[derive(Deserialize, Serialize)]
pub struct UploadFile {
    pub name: String,
    pub size: u64,
    pub media_type: String,
    pub fingerprint: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct DocumentInfo {
    pub id: String,
    pub name: String,
    pub size: i64,
    pub updated_at: i64,
    pub trashed_at: Option<i64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct PendingUpload {
    pub id: String,
    pub name: String,
    pub target: Option<String>,
    pub size: i64,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct WorkspaceInfo {
    pub folder: MemberFolder,
    pub documents: Vec<DocumentInfo>,
    pub pending: Vec<PendingUpload>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum DocumentResponse {
    Workspace {
        workspace: WorkspaceInfo,
    },
    Upload {
        id: String,
        completed: Vec<u32>,
        published: bool,
    },
    Part {
        url: String,
        direct: bool,
    },
    Download {
        url: String,
    },
    Done,
}

pub(crate) struct RequestError {
    pub(crate) status: u16,
    pub(crate) message: String,
}

impl RequestError {
    pub(crate) fn unavailable() -> Self {
        Self {
            status: 0,
            message: "Could not reach the file service. Try again.".into(),
        }
    }
}

pub(crate) async fn send(
    team_key: &str,
    member_id: &str,
    action: &DocumentAction,
) -> Result<DocumentResponse, RequestError> {
    let response = gloo_net::http::Request::post(&format!("/api/folder/{member_id}/documents"))
        .header(TEAM_HEADER, team_key)
        .json(action)
        .map_err(|_| RequestError::unavailable())?
        .send()
        .await
        .map_err(|_| RequestError::unavailable())?;
    if response.ok() {
        response
            .json()
            .await
            .map_err(|_| RequestError::unavailable())
    } else {
        Err(RequestError {
            status: response.status(),
            message: response
                .json::<FolderError>()
                .await
                .map(|error| error.message)
                .unwrap_or_else(|_| "The file request could not be completed.".into()),
        })
    }
}
