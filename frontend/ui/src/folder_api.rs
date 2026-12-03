use serde::{Deserialize, Serialize};

pub const TEAM_HEADER: &str = "x-bpm-team";

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FolderAction {
    Current,
    Select { member_id: String },
    Setup { pin: String, confirmation: String },
    Unlock { member_id: String, pin: String },
    Lock,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MemberFolder {
    pub member_id: String,
    pub display_name: String,
}

#[derive(Deserialize, Serialize)]
pub struct FolderResponse {
    pub folders: Vec<MemberFolder>,
    #[serde(flatten)]
    pub view: FolderView,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum FolderView {
    Dashboard,
    EnterPin { folder: MemberFolder, starter: bool },
    SetPin { folder: MemberFolder },
    Open { folder: MemberFolder },
}

#[derive(Deserialize, Serialize)]
pub struct FolderError {
    pub message: String,
}

pub(crate) async fn send(team_key: &str, action: &FolderAction) -> Result<FolderResponse, String> {
    const UNAVAILABLE: &str = "Unable to reach the folder service. Try again.";

    let response = gloo_net::http::Request::post("/api/folder")
        .header(TEAM_HEADER, team_key)
        .json(action)
        .map_err(|_| UNAVAILABLE.to_string())?
        .send()
        .await
        .map_err(|_| UNAVAILABLE.to_string())?;

    if response.ok() {
        response.json().await.map_err(|_| UNAVAILABLE.to_string())
    } else {
        Err(response
            .json::<FolderError>()
            .await
            .map(|error| error.message)
            .unwrap_or_else(|_| UNAVAILABLE.to_string()))
    }
}
