//! 远程图片逐跳验证当前文档的授权来源。响应、重定向和等待共享同一份传输预算。

use std::{
    collections::BTreeSet,
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use reqwest::{Client, Response, StatusCode, header::LOCATION, redirect::Policy};
use url::Url;

const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;
const REDIRECT_LIMIT: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Debug, Eq, PartialEq)]
pub(super) enum FetchError {
    Origin(String),
    Failed(String),
}

impl FetchError {
    fn cancelled() -> Self {
        Self::Failed("已取消远程图片加载。".into())
    }

    fn too_large() -> Self {
        Self::Failed("远程图片响应超过 16 MiB。".into())
    }
}

/// 在后台下载图片；返回响应字节、待授权的来源或脱敏错误。取消同时中止等待中的请求。
pub(super) fn fetch(
    url: &Url,
    allowed: &BTreeSet<String>,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, FetchError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| FetchError::Failed("无法启动远程图片网络任务。".into()))?;
    let result = runtime.block_on(async {
        let client = Client::builder()
            .redirect(Policy::none())
            .referer(false)
            .build()
            .map_err(|_| FetchError::Failed("无法初始化远程图片网络连接。".into()))?;
        let download = download(url.clone(), allowed, cancelled, |target| {
            let request = client.get(target);
            async move {
                request
                    .send()
                    .await
                    .map_err(|_| FetchError::Failed("远程图片请求失败，请检查网络连接。".into()))
            }
        });
        wait_for_download(download, cancelled, REQUEST_TIMEOUT).await
    });
    // 系统的域名解析可能阻塞；已取消的 HTTP 任务不能因为等待系统解析线程退出而占住下载名额。
    runtime.shutdown_background();
    result
}

/// 连接、响应头和正文都可能长时间没有进展，独立计时才能在这些阶段撤回请求。
async fn wait_for_download(
    download: impl Future<Output = Result<Vec<u8>, FetchError>>,
    cancelled: &AtomicBool,
    timeout: Duration,
) -> Result<Vec<u8>, FetchError> {
    let cancellation = async {
        while !cancelled.load(Ordering::Relaxed) {
            tokio::time::sleep(CANCEL_INTERVAL).await;
        }
    };
    tokio::select! {
        biased;
        _ = cancellation => Err(FetchError::cancelled()),
        _ = tokio::time::sleep(timeout) => Err(FetchError::Failed("远程图片请求超时。".into())),
        result = download => result,
    }
}

/// 发送前验证每一跳。重定向只传递来源信息，完整路径、查询和服务器正文均不进入提示。
async fn download<F>(
    mut target: Url,
    allowed: &BTreeSet<String>,
    cancelled: &AtomicBool,
    mut request: impl FnMut(Url) -> F,
) -> Result<Vec<u8>, FetchError>
where
    F: Future<Output = Result<Response, FetchError>>,
{
    let mut redirects = 0;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(FetchError::cancelled());
        }
        if !matches!(target.scheme(), "http" | "https")
            || !target.has_host()
            || !target.username().is_empty()
            || target.password().is_some()
        {
            return Err(FetchError::Failed("远程图片地址不受支持。".into()));
        }
        let origin = target.origin().ascii_serialization();
        if !allowed.contains(&origin) {
            return Err(FetchError::Origin(origin));
        }
        target.set_fragment(None);
        let mut response = request(target.clone()).await?;
        let status = response.status();
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            if redirects >= REDIRECT_LIMIT {
                return Err(FetchError::Failed("远程图片重定向次数过多。".into()));
            }
            let next = response
                .headers()
                .get(LOCATION)
                .and_then(|header| header.to_str().ok())
                .and_then(|location| target.join(location).ok())
                .ok_or_else(|| FetchError::Failed("远程图片重定向地址无效。".into()))?;
            if target.scheme() == "https" && next.scheme() == "http" {
                return Err(FetchError::Failed("已阻止远程图片降级到 HTTP。".into()));
            }
            target = next;
            redirects += 1;
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::Failed(format!(
                "远程图片服务器返回 HTTP {}。",
                status.as_u16()
            )));
        }
        if response
            .content_length()
            .is_some_and(|length| length > RESPONSE_LIMIT as u64)
        {
            return Err(FetchError::too_large());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FetchError::Failed("远程图片响应读取失败。".into()))?
        {
            if cancelled.load(Ordering::Relaxed) {
                return Err(FetchError::cancelled());
            }
            if chunk.len() > RESPONSE_LIMIT - bytes.len() {
                return Err(FetchError::too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
    }
}

#[cfg(test)]
mod tests;
