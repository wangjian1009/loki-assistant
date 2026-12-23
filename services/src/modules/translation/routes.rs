use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use loki_services_macros::loki_api;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    TranslationService,
    engine::{Batch, Engine, Kind, Segment},
};
use crate::http::{
    error::{self, ErrorSource},
    sse,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    source_language: String,
    target_language: String,
    segments: Vec<Segment>,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TranslationEvent {
    Started { total: usize },
    Segment { id: String, text: String },
    Completed,
    Failed { message: String },
}

impl sse::SseEvent for TranslationEvent {
    const EVENT: &'static str = "translation";
}

fn language(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 35
        && value
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl Request {
    pub fn valid(&self) -> bool {
        let mut seen = HashSet::new();
        language(&self.source_language)
            && language(&self.target_language)
            && self.target_language != "auto"
            && (1..=2048).contains(&self.segments.len())
            && self.segments.iter().all(|s| {
                !s.id.trim().is_empty()
                    && s.id.len() <= 128
                    && seen.insert(&s.id)
                    && !s.text.trim().is_empty()
                    && s.text.len() <= 16 * 1024
            })
            && self.segments.iter().map(|s| s.text.len()).sum::<usize>() <= 1024 * 1024
    }

    pub fn batches(self) -> Vec<Batch> {
        let title = self
            .segments
            .iter()
            .find(|s| s.kind == Kind::Title)
            .map(|s| s.text.chars().take(256).collect::<String>())
            .unwrap_or_default();
        let mut batches: Vec<Batch> = Vec::new();
        let mut bytes = 0;
        for segment in self.segments {
            let limit = if batches.len() == 1 { 3 } else { 24 };
            if batches.last().is_none_or(|batch| {
                batch.segments.len() >= limit || bytes + segment.text.len() > 6000
            }) {
                batches.push(Batch {
                    source_language: self.source_language.clone(),
                    target_language: self.target_language.clone(),
                    title: title.clone(),
                    segments: Vec::new(),
                });
                bytes = 0;
            }
            bytes += segment.text.len();
            batches
                .last_mut()
                .expect("已创建批次")
                .segments
                .push(segment);
        }
        batches
    }
}

fn unavailable(message: &str) -> Response {
    error::response(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorSource::Services,
        "translation-not-configured",
        message,
    )
}

#[loki_api(
    module = "translation",
    mount = "Arc<TranslationService>",
    id = "translate",
    method = "POST",
    path = "/translation/translations",
    access = "paired",
    sse_event = TranslationEvent,
    summary = "翻译文本段落",
    description = "提交源语言、目标语言和有序段落，通过 SSE 按原顺序接收译文。"
)]
async fn translate(
    State(service): State<Arc<TranslationService>>,
    headers: HeaderMap,
    body: Result<Json<Request>, JsonRejection>,
) -> Result<Response, Response> {
    if !sse::accepts_event_stream(&headers) {
        return Err((
            [(header::VARY, "Accept")],
            error::response(
                StatusCode::NOT_ACCEPTABLE,
                ErrorSource::Services,
                "translation-sse-required",
                "翻译请求须接受 text/event-stream。",
            ),
        )
            .into_response());
    }
    let Ok(Json(request)) = body else {
        return Err(invalid_request());
    };
    if !request.valid() {
        return Err(invalid_request());
    }
    let settings = service.settings().await.map_err(unavailable)?;
    let address = *service
        .address
        .get()
        .ok_or_else(|| unavailable("本机翻译代理尚未启动。"))?;
    let engine = Arc::new(Engine::new(address, settings).map_err(unavailable)?);
    let total = request.segments.len();
    let jobs = stream::iter(request.batches())
        .map(move |batch| {
            let engine = engine.clone();
            let service = service.clone();
            async move { service.translate(engine, batch).await }
        })
        .buffered(2);
    let results = stream::unfold(Some(jobs), |jobs| async move {
        let mut jobs = jobs?;
        let (events, next) = match jobs.next().await {
            Some(Ok(batch)) => (
                batch
                    .into_iter()
                    .map(|s| TranslationEvent::Segment {
                        id: s.id,
                        text: s.text,
                    })
                    .collect(),
                Some(jobs),
            ),
            Some(Err(message)) => (
                vec![TranslationEvent::Failed {
                    message: message.to_owned(),
                }],
                None,
            ),
            None => (vec![TranslationEvent::Completed], None),
        };
        Some((stream::iter(events), next))
    })
    .flatten();
    let started = stream::once(async move { TranslationEvent::Started { total } });
    Ok((
        [
            (header::VARY, "Accept"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        sse::response(started.chain(results)),
    )
        .into_response())
}

fn invalid_request() -> Response {
    error::response(
        StatusCode::BAD_REQUEST,
        ErrorSource::Services,
        "invalid-request",
        "翻译请求的语言、段落 ID 或正文不符合要求。",
    )
}
