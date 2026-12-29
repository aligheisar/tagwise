use crate::{Control, Error};
use reqwest::Client;
use serde_json::Value;
use std::{future::Future, time::Duration};

pub(crate) const MAX_BODY: usize = 1024 * 1024;

pub(crate) fn client() -> Result<Client, Error> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(transport)
}

pub(crate) fn run<T>(
    control: &Control,
    future: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    control.check()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::Transport(error.to_string()))?
        .block_on(async {
            let watch = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    control.check()?;
                }
            };
            tokio::select! {
                biased;
                result = watch => result,
                result = future => { control.check()?; result }
            }
        })
}

pub(crate) async fn read(request: reqwest::RequestBuilder) -> Result<Value, Error> {
    let mut response = send(request).await?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(invalid)
}
pub(crate) async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, Error> {
    request
        .send()
        .await
        .map_err(transport)?
        .error_for_status()
        .map_err(transport)
}

pub(crate) fn transport(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Transport(error.without_url().to_string())
    }
}

pub(crate) fn invalid(error: serde_json::Error) -> Error {
    Error::Invalid(error.to_string())
}
