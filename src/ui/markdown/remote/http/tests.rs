use super::*;
use std::{
    future::{pending, ready},
    pin::Pin,
    task::{Context, Poll},
};

use http_body::{Body, Frame};
use reqwest::Body as HttpBody;

const ORIGIN: &str = "https://images.example";
type TestResponse = http::Response<HttpBody>;

fn response(status: u16, location: Option<&str>, body: impl Into<HttpBody>) -> TestResponse {
    let mut builder = http::Response::builder().status(status);
    if let Some(location) = location {
        builder = builder.header(LOCATION, location);
    }
    builder.body(body.into()).unwrap()
}

/// 记录实际送交传输的 URL，便于确认授权发生于请求前。测试响应从内存读取。
async fn simulate(
    url: &str,
    origins: &[&str],
    responses: impl IntoIterator<Item = TestResponse>,
) -> (Result<Vec<u8>, FetchError>, Vec<String>) {
    let mut sent = Vec::new();
    let mut responses = responses.into_iter();
    let result = download(
        Url::parse(url).unwrap(),
        &origins.iter().map(|s| (*s).to_owned()).collect(),
        &AtomicBool::new(false),
        |url| {
            sent.push(url.to_string());
            ready(Ok(responses.next().expect("意外发送了额外请求").into()))
        },
    )
    .await;
    (result, sent)
}

#[test]
fn fetch_returns_an_origin_or_cancellation_before_connecting() {
    let url = Url::parse(ORIGIN).unwrap();
    assert_eq!(
        fetch(&url, &BTreeSet::new(), &AtomicBool::new(false)),
        Err(FetchError::Origin(ORIGIN.into()))
    );
    assert_eq!(
        fetch(
            &url,
            &BTreeSet::from([ORIGIN.into()]),
            &AtomicBool::new(true)
        ),
        Err(FetchError::cancelled())
    );
}

#[tokio::test]
async fn unfamiliar_origins_require_permission_before_first_request_and_after_redirect() {
    let (result, sent) = simulate("https://images.example/item?version=2", &[], []).await;
    assert_eq!(result, Err(FetchError::Origin(ORIGIN.into())));
    assert!(sent.is_empty());

    let (result, sent) = simulate(
        ORIGIN,
        &[ORIGIN],
        [response(
            302,
            Some("https://cdn.example/item?version=2"),
            "",
        )],
    )
    .await;
    assert_eq!(
        result,
        Err(FetchError::Origin("https://cdn.example".into()))
    );
    assert_eq!(sent, ["https://images.example/"]);
}

#[tokio::test]
async fn three_validated_redirects_can_return_bytes() {
    let (result, sent) = simulate(
        ORIGIN,
        &[ORIGIN, "https://cdn.example"],
        [
            response(301, Some("/start"), ""),
            response(307, Some("https://cdn.example/image"), ""),
            response(308, Some("final#preview"), ""),
            response(200, None, "image"),
        ],
    )
    .await;
    assert_eq!(result.unwrap(), b"image");
    assert_eq!(
        sent,
        [
            "https://images.example/",
            "https://images.example/start",
            "https://cdn.example/image",
            "https://cdn.example/final"
        ]
    );
}

#[tokio::test]
async fn redirect_limit_downgrades_and_unsafe_targets_stop_the_transfer() {
    for destination in [
        "http://images.example/",
        "file:///image",
        "https://viewer@images.example/picture",
    ] {
        let (result, sent) = simulate(
            ORIGIN,
            &[ORIGIN, "http://images.example"],
            [response(302, Some(destination), "")],
        )
        .await;
        assert!(matches!(result, Err(FetchError::Failed(_))));
        assert_eq!(sent.len(), 1);
    }
    let (result, sent) = simulate(
        ORIGIN,
        &[ORIGIN],
        (0..4).map(|_| response(302, Some("/loop"), "")),
    )
    .await;
    assert!(matches!(result, Err(FetchError::Failed(_))));
    assert_eq!(sent.len(), 4);
}

#[tokio::test]
async fn status_and_invalid_redirect_errors_only_return_safe_diagnostics() {
    let (result, _) = simulate(
        "https://images.example/folder/picture?version=2",
        &[ORIGIN],
        [response(404, None, "server detail")],
    )
    .await;
    assert_eq!(
        result,
        Err(FetchError::Failed("远程图片服务器返回 HTTP 404。".into()))
    );
    let (result, _) = simulate(ORIGIN, &[ORIGIN], [response(302, None, "")]).await;
    assert!(matches!(result, Err(FetchError::Failed(_))));
}

/// 不提供长度提示的响应可验证分块累计边界，也可在测试中模拟传输中断。
struct Blocks {
    remaining: usize,
    fails: bool,
}

impl Body for Blocks {
    type Data = &'static [u8];
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        static BLOCK: [u8; 64 * 1024] = [1; 64 * 1024];
        if self.remaining == 0 {
            if std::mem::take(&mut self.fails) {
                return Poll::Ready(Some(Err(std::io::Error::other("测试响应中断"))));
            }
            return Poll::Ready(None);
        }
        let length = self.remaining.min(BLOCK.len());
        self.remaining -= length;
        Poll::Ready(Some(Ok(Frame::data(&BLOCK[..length]))))
    }
}

#[tokio::test]
async fn body_limits_apply_to_streamed_bytes_and_incomplete_bodies_fail() {
    for (length, fails) in [
        (RESPONSE_LIMIT, false),
        (RESPONSE_LIMIT + 1, false),
        (9, true),
    ] {
        let body = HttpBody::wrap(Blocks {
            remaining: length,
            fails,
        });
        let (result, _) = simulate(ORIGIN, &[ORIGIN], [response(200, None, body)]).await;
        if fails {
            assert_eq!(
                result,
                Err(FetchError::Failed("远程图片响应读取失败。".into()))
            );
        } else if length == RESPONSE_LIMIT {
            assert_eq!(result.unwrap().len(), RESPONSE_LIMIT);
        } else {
            assert_eq!(result, Err(FetchError::too_large()));
        }
    }
}

#[tokio::test]
async fn cancellation_and_deadline_drop_a_stalled_request() {
    let cancelled = AtomicBool::new(false);
    let cancel = async {
        tokio::task::yield_now().await;
        cancelled.store(true, Ordering::Relaxed);
    };
    let (result, ()) = tokio::join!(
        wait_for_download(pending(), &cancelled, REQUEST_TIMEOUT),
        cancel
    );
    assert_eq!(result, Err(FetchError::cancelled()));

    let result = wait_for_download(pending(), &AtomicBool::new(false), Duration::ZERO).await;
    assert_eq!(result, Err(FetchError::Failed("远程图片请求超时。".into())));
}
