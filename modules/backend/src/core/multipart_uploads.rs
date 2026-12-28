//! Lists and aborts unfinished S3 multipart uploads. `object_store` can abort an upload but not list
//! them, so the listing is a request signed here

use axum::http::{Method, StatusCode};
use chrono::{DateTime, Utc};
use object_store::ClientOptions;
use object_store::aws::{AmazonS3, AwsAuthorizer, AwsCredential};
use object_store::client::{
  HttpClient, HttpConnector, HttpError, HttpRequest, HttpRequestBody, ReqwestConnector,
};
use object_store::multipart::MultipartStore;
use serde::Deserialize;
use tracing::warn;

use crate::core::app_config::StorageConfig;
use crate::core::error::{ServerError, StartupError};
use crate::core::storage::{StorageError, map_error, parse_key};

pub struct MultipartUploads {
  store: AmazonS3,
  client: HttpClient,
  credential: AwsCredential,
  region: String,
  list_url: String,
}

/// One page of `ListMultipartUploads`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UploadPage {
  #[serde(default)]
  is_truncated: bool,
  #[serde(default, rename = "Upload")]
  uploads: Vec<Upload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Upload {
  key: String,
  upload_id: String,
  initiated: DateTime<Utc>,
}

impl MultipartUploads {
  pub fn new(
    store: AmazonS3,
    config: &StorageConfig,
    options: &ClientOptions,
  ) -> Result<Self, ServerError> {
    let client = ReqwestConnector::default()
      .connect(options)
      .map_err(|e| StartupError::VarError(format!("Invalid storage configuration: {e}")))?;

    Ok(Self {
      store,
      client,
      credential: AwsCredential {
        key_id: config.access_key_id.clone(),
        secret_key: config.secret_access_key.clone(),
        token: None,
      },
      region: config.region.clone(),
      list_url: format!("{}/{}?uploads=", config.endpoint, config.bucket),
    })
  }

  /// Aborts the uploads that started before `before` and returns their number
  pub async fn abort_older_than(&self, before: DateTime<Utc>) -> Result<usize, StorageError> {
    let mut aborted = 0;
    loop {
      let page = self.list().await?;
      let mut aborted_on_page = 0;
      for upload in page.uploads.iter().filter(|u| u.initiated < before) {
        let location = parse_key(&upload.key)?;
        match self
          .store
          .abort_multipart(&location, &upload.upload_id)
          .await
          .map_err(|e| map_error(&upload.key, e))
        {
          Ok(()) => aborted_on_page += 1,
          // Finished or aborted since it was listed
          Err(StorageError::NotFound(_)) => {}
          Err(err @ StorageError::Unavailable(_)) => return Err(err),
          Err(err) => warn!(key = %upload.key, error = %err, "Failed to abort unfinished upload"),
        }
      }
      aborted += aborted_on_page;

      // Aborted uploads make room for the rest on the first page
      if !page.is_truncated || aborted_on_page == 0 {
        return Ok(aborted);
      }
    }
  }

  async fn list(&self) -> Result<UploadPage, StorageError> {
    let mut request = HttpRequest::new(HttpRequestBody::empty());
    *request.method_mut() = Method::GET;
    *request.uri_mut() = self
      .list_url
      .parse()
      .map_err(|e| StorageError::Other(format!("Invalid storage URL: {e}")))?;
    AwsAuthorizer::new(&self.credential, "s3", &self.region)
      .try_authorize(&mut request, None)
      .map_err(|e| map_error("", e))?;

    let response = self.client.execute(request).await.map_err(unavailable)?;
    let status = response.status();
    let body = response.into_body().bytes().await.map_err(unavailable)?;
    if !status.is_success() {
      let message = format!(
        "Listing unfinished uploads gave {status}: {}",
        String::from_utf8_lossy(&body)
      );
      return Err(
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
          StorageError::Unavailable(message)
        } else {
          StorageError::Other(message)
        },
      );
    }

    parse_page(&body)
  }
}

fn unavailable(err: HttpError) -> StorageError {
  StorageError::Unavailable(format!("Failed listing unfinished uploads: {err}"))
}

fn parse_page(body: &[u8]) -> Result<UploadPage, StorageError> {
  quick_xml::de::from_reader(body)
    .map_err(|e| StorageError::Other(format!("Invalid list of unfinished uploads: {e}")))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn page_without_uploads_is_empty() {
    let page = parse_page(
      br#"<?xml version="1.0" encoding="UTF-8"?>
        <ListMultipartUploadsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
          <Bucket>videos</Bucket><MaxUploads>1000</MaxUploads><IsTruncated>false</IsTruncated>
        </ListMultipartUploadsResult>"#,
    )
    .unwrap();

    assert!(page.uploads.is_empty());
    assert!(!page.is_truncated);
  }

  #[test]
  fn invalid_page_is_an_error() {
    assert!(parse_page(b"<html>").is_err());
  }
}
