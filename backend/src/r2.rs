use std::{env, io, time::Duration};

use axum::http::StatusCode;
use reqwest::{Client, Method, Response, Url};
use rusty_s3::{
    actions::{CreateMultipartUpload, ListParts, ListPartsResponse},
    Bucket, Credentials, S3Action, UrlStyle,
};
use tokio::{fs::File, io::AsyncWriteExt};

use crate::access::ApiError;

const LINK_LIFETIME: Duration = Duration::from_secs(120);

pub(crate) struct R2 {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
}

impl R2 {
    pub(crate) fn from_env() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let [endpoint, bucket, key, secret] = [
            "BPM_R2_ENDPOINT",
            "BPM_R2_BUCKET",
            "BPM_R2_ACCESS_KEY_ID",
            "BPM_R2_SECRET_ACCESS_KEY",
        ]
        .map(|name| env::var(name).ok().filter(|value| !value.is_empty()));
        if endpoint.is_none() && bucket.is_none() && key.is_none() && secret.is_none() {
            return Ok(None);
        }
        let (Some(endpoint), Some(bucket), Some(key), Some(secret)) =
            (endpoint, bucket, key, secret)
        else {
            return Err(
                io::Error::other("Set all four BPM_R2 variables to enable R2 storage.").into(),
            );
        };
        let endpoint = Url::parse(&endpoint)?;
        if endpoint.scheme() != "https" && endpoint.host_str() != Some("127.0.0.1") {
            return Err(io::Error::other("The R2 endpoint must use HTTPS.").into());
        }
        Ok(Some(Self {
            bucket: Bucket::new(endpoint, UrlStyle::Path, bucket, "auto")?,
            credentials: Credentials::new(key, secret),
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(45))
                .build()?,
        }))
    }

    pub(crate) async fn create(&self, key: &str, disposition: &str) -> Result<String, ApiError> {
        let mut action = self
            .bucket
            .create_multipart_upload(Some(&self.credentials), key);
        action
            .headers_mut()
            .insert("content-type", "application/octet-stream");
        action
            .headers_mut()
            .insert("content-disposition", disposition);
        action
            .headers_mut()
            .insert("cache-control", "private, no-store");
        let response = self
            .client
            .post(action.sign(LINK_LIFETIME))
            .header("content-type", "application/octet-stream")
            .header("content-disposition", disposition)
            .header("cache-control", "private, no-store")
            .send()
            .await
            .map_err(connection_error)?;
        let xml = checked(response)?.text().await.map_err(connection_error)?;
        let created = CreateMultipartUpload::parse_response(&xml).map_err(storage_error)?;
        Ok(created.upload_id().to_string())
    }

    pub(crate) fn sign_part(&self, key: &str, upload: &str, number: u16, size: u64) -> String {
        let mut action = self
            .bucket
            .upload_part(Some(&self.credentials), key, number, upload);
        action
            .headers_mut()
            .insert("content-length", size.to_string());
        action.sign(LINK_LIFETIME).into()
    }

    pub(crate) async fn parts(
        &self,
        key: &str,
        upload: &str,
    ) -> Result<ListPartsResponse, ApiError> {
        let action = self.bucket.list_parts(Some(&self.credentials), key, upload);
        let response = self
            .request(Method::GET, action.sign(LINK_LIFETIME))
            .await?;
        let xml = checked(response)?.text().await.map_err(connection_error)?;
        ListParts::parse_response(&xml).map_err(storage_error)
    }

    pub(crate) async fn complete<'a>(
        &'a self,
        key: &'a str,
        upload: &'a str,
        etags: impl Iterator<Item = &'a str>,
    ) -> Result<(), ApiError> {
        let action =
            self.bucket
                .complete_multipart_upload(Some(&self.credentials), key, upload, etags);
        let response = self
            .client
            .post(action.sign(LINK_LIFETIME))
            .header("content-type", "application/xml")
            .body(action.body())
            .send()
            .await
            .map_err(connection_error)?;
        // S3 may send an error inside the response body after returning HTTP 200.
        let xml = checked(response)?.text().await.map_err(connection_error)?;
        if !xml.contains("<CompleteMultipartUploadResult") {
            return Err(storage_error(
                "multipart completion did not return a result",
            ));
        }
        Ok(())
    }

    pub(crate) async fn size(&self, key: &str) -> Result<Option<u64>, ApiError> {
        let action = self.bucket.head_object(Some(&self.credentials), key);
        let response = self
            .request(Method::HEAD, action.sign(LINK_LIFETIME))
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let size = checked(response)?
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| storage_error("object size is missing"))?;
        Ok(Some(size))
    }

    pub(crate) fn download(&self, key: &str, disposition: String) -> String {
        let mut action = self.bucket.get_object(Some(&self.credentials), key);
        action
            .query_mut()
            .insert("response-content-disposition", disposition);
        action
            .query_mut()
            .insert("response-cache-control", "private, no-store");
        action.sign(LINK_LIFETIME).into()
    }

    pub(crate) async fn download_to(
        &self,
        key: &str,
        file: &mut File,
        expected_size: u64,
    ) -> Result<(), ApiError> {
        let action = self.bucket.get_object(Some(&self.credentials), key);
        let response = self
            .client
            .get(action.sign(LINK_LIFETIME))
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(connection_error)?;
        let mut response = checked(response)?;
        let mut size = 0;
        while let Some(bytes) = response.chunk().await.map_err(connection_error)? {
            size += bytes.len() as u64;
            if size > expected_size {
                return Err(storage_error("download exceeded the recorded object size"));
            }
            file.write_all(&bytes).await.map_err(ApiError::internal)?;
        }
        if size != expected_size {
            return Err(storage_error(
                "download did not match the recorded object size",
            ));
        }
        file.flush().await.map_err(ApiError::internal)?;
        Ok(())
    }

    pub(crate) async fn discard(&self, key: &str, upload: Option<&str>) -> Result<(), ApiError> {
        if let Some(upload) = upload {
            let action = self
                .bucket
                .abort_multipart_upload(Some(&self.credentials), key, upload);
            let response = self
                .request(Method::DELETE, action.sign(LINK_LIFETIME))
                .await?;
            if response.status() != StatusCode::NOT_FOUND {
                checked(response)?;
            }
        }
        let action = self.bucket.delete_object(Some(&self.credentials), key);
        let response = self
            .request(Method::DELETE, action.sign(LINK_LIFETIME))
            .await?;
        if response.status() != StatusCode::NOT_FOUND {
            checked(response)?;
        }
        Ok(())
    }

    async fn request(&self, method: Method, url: Url) -> Result<Response, ApiError> {
        self.client
            .request(method, url)
            .send()
            .await
            .map_err(connection_error)
    }
}

fn checked(response: Response) -> Result<Response, ApiError> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(storage_error(response.status()))
    }
}

fn connection_error(error: reqwest::Error) -> ApiError {
    storage_error(error.without_url())
}

fn storage_error(error: impl std::fmt::Display) -> ApiError {
    log::warn!("R2 request failed: {error}");
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "Storage is temporarily unavailable. Try again.",
    )
}
