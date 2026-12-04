use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use http::Method;
use serde::{Deserialize, Serialize};

use crate::{
    network::{
        InvalidRequestReason, NetworkReason, Outcome, QueryParameter, RequestBody, RequestHandle,
        ResponsError, ServiceRequest, ServicesFailure, ServicesReason, SseEvent, SseUpdate,
    },
    service_proxy::ServiceProxy,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Block {
    pub title: String,
    pub tags: Vec<String>,
    pub properties: BTreeMap<String, String>,
    pub content: String,
}

struct Batch {
    date: String,
    blocks: Vec<Block>,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub from: Option<String>,
    pub to: Option<String>,
    pub tag: Vec<String>,
    pub local_tag: Vec<String>,
    pub property: Vec<String>,
    pub r#where: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub fixed_strings: bool,
    pub ignore_case: bool,
    pub tasks: bool,
    pub state: Vec<String>,
}

impl Query {
    fn into_request(self) -> ServiceRequest {
        let mut request = ServiceRequest::get("/doc/daily/blocks");
        let mut push = |name: &str, value: String| {
            request.query.push(QueryParameter {
                name: name.into(),
                value,
            });
        };
        if let Some(from) = self.from {
            push("from", from);
        }
        if let Some(to) = self.to {
            push("to", to);
        }
        for (name, values) in [
            ("tag", self.tag),
            ("local_tag", self.local_tag),
            ("property", self.property),
            ("state", self.state),
        ] {
            for value in values {
                push(name, value);
            }
        }
        for (name, value) in [
            ("where", self.r#where),
            ("title", self.title),
            ("body", self.body),
        ] {
            if let Some(value) = value {
                push(name, value);
            }
        }
        for (name, enabled) in [
            ("fixed_strings", self.fixed_strings),
            ("ignore_case", self.ignore_case),
            ("tasks", self.tasks),
        ] {
            if enabled {
                push(name, "true".into());
            }
        }
        request
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Update {
    pub blocks: Vec<Block>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_blocks: Option<Vec<Block>>,
}

impl Update {
    fn into_request(self, date: &str) -> Result<ServiceRequest<RequestBody>, ResponsError> {
        if date.len() != 10
            || !date.bytes().enumerate().all(|(index, byte)| match index {
                4 | 7 => byte == b'-',
                _ => byte.is_ascii_digit(),
            })
        {
            return Err(InvalidRequestReason::InvalidPath.into());
        }
        Ok(ServiceRequest {
            method: Method::PATCH,
            path: format!("/doc/daily/{date}/blocks"),
            query: Vec::new(),
            headers: vec![],
            body: Some(RequestBody::json(self)?),
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Blocks {
        date: String,
        blocks: Vec<Block>,
    },
    BlockFragment {
        date: String,
        part: usize,
        last: bool,
        content: String,
    },
    Done,
    Failed {
        status: u16,
        code: String,
        message: String,
    },
}

struct Fragment {
    date: String,
    next_part: usize,
    content: String,
}

#[derive(Default)]
struct Response {
    request_id: Option<String>,
    fragment: Option<Fragment>,
    terminal: Option<Result<(), ResponsError>>,
}

impl Response {
    fn invalid(&self) -> ResponsError {
        let mut error = ResponsError::from(NetworkReason::InvalidResponse);
        error.set_context(self.request_id.clone(), Outcome::Unknown);
        error
    }

    fn finish(&mut self, result: Result<(), ResponsError>) -> Result<(), ResponsError> {
        result.and_then(|()| self.terminal.take().unwrap_or_else(|| Err(self.invalid())))
    }

    fn receive(&mut self, update: SseUpdate<SseEvent<Event>>) -> Option<Batch> {
        match update {
            SseUpdate::Opened(response) => {
                self.request_id = Some(response.request_id.to_string());
                None
            }
            SseUpdate::Event(event) => match self.event(event) {
                Ok(batch) => batch,
                Err(error) => {
                    self.terminal = Some(Err(error));
                    self.fragment = None;
                    None
                }
            },
        }
    }

    fn event(&mut self, event: SseEvent<Event>) -> Result<Option<Batch>, ResponsError> {
        if event.event != "daily" || self.terminal.is_some() {
            return Err(self.invalid());
        }
        match event.data {
            Event::Blocks { date, blocks } if self.fragment.is_none() => {
                return Ok(Some(Batch { date, blocks }));
            }
            Event::BlockFragment {
                date,
                part,
                last,
                content,
            } => {
                if self.fragment.is_none() && part != 0 {
                    return Err(self.invalid());
                }
                let fragment = self.fragment.get_or_insert_with(|| Fragment {
                    date: date.clone(),
                    next_part: 0,
                    content: String::new(),
                });
                if fragment.date != date || fragment.next_part != part {
                    return Err(self.invalid());
                }
                fragment.content.push_str(&content);
                if last {
                    let fragment = self.fragment.take().unwrap();
                    let block =
                        serde_json::from_str(&fragment.content).map_err(|_| self.invalid())?;
                    return Ok(Some(Batch {
                        date,
                        blocks: vec![block],
                    }));
                }
                fragment.next_part += 1;
            }
            Event::Done if self.fragment.is_none() => self.terminal = Some(Ok(())),
            Event::Failed {
                status,
                code,
                message,
            } if (400..600).contains(&status) && !code.is_empty() && !message.is_empty() => {
                self.terminal = Some(Err(ResponsError::Services(ServicesFailure {
                    reason: ServicesReason::Rejected,
                    message,
                    request_id: self.request_id.clone(),
                    outcome: if status >= 500 {
                        Outcome::Unknown
                    } else {
                        Outcome::Rejected
                    },
                    status,
                    source: "services".into(),
                    code,
                })));
                self.fragment = None;
            }
            _ => return Err(self.invalid()),
        }
        Ok(None)
    }
}

#[derive(Clone)]
pub struct Daily {
    proxy: Arc<ServiceProxy>,
}

impl Daily {
    pub fn new(proxy: Arc<ServiceProxy>) -> Self {
        Self { proxy }
    }

    /// 按服务端顺序逐块回调。收到结束回调成功后，查询结果才完整。
    pub fn query(
        &self,
        endpoint: &str,
        query: Query,
        received: impl FnMut(&str, Block) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        self.request(endpoint, query.into_request(), received, ended)
    }

    /// 服务保存日记后逐块回调。中途断开时可查询该日核对写入结果。
    pub fn update(
        &self,
        endpoint: &str,
        date: &str,
        update: Update,
        received: impl FnMut(&str, Block) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        self.request(endpoint, update.into_request(date)?, received, ended)
    }

    fn request(
        &self,
        endpoint: &str,
        request: ServiceRequest<impl Into<RequestBody> + Clone + Send + Sync + 'static>,
        mut received: impl FnMut(&str, Block) + Send + 'static,
        ended: impl FnOnce(Result<(), ResponsError>) + Send + 'static,
    ) -> Result<RequestHandle, ResponsError> {
        let generation = self.proxy.bound_generation(endpoint)?;
        let state = Arc::new(Mutex::new(Response::default()));
        let finish = Arc::clone(&state);
        Ok(self.proxy.request_sse(
            generation,
            request,
            move |update| {
                let batch = state.lock().unwrap().receive(update);
                if let Some(Batch { date, blocks }) = batch {
                    for block in blocks {
                        received(&date, block);
                    }
                }
            },
            move |result| {
                let result = finish.lock().unwrap().finish(result);
                ended(result);
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(response: &mut Response, data: serde_json::Value) -> Option<Batch> {
        response.receive(SseUpdate::Event(
            serde_json::from_value(json!({"event": "daily", "data": data})).unwrap(),
        ))
    }

    #[test]
    fn reassembles_fragments_and_checks_terminal_event() {
        let block = Block {
            title: "健康指标".into(),
            tags: vec!["health".into()],
            properties: BTreeMap::new(),
            content: "体重 68.4 kg\n".into(),
        };
        let text = serde_json::to_string(&block).unwrap();
        let (first, last) = text.split_at(text.find("体重").unwrap());
        let mut response = Response::default();
        let mut other_query = Response::default();
        assert!(
            event(
                &mut response,
                json!({
                    "type": "block_fragment", "date": "2026-12-01",
                    "part": 0, "last": false, "content": first
                })
            )
            .is_none()
        );
        event(&mut other_query, json!({"type": "done"}));
        assert!(other_query.finish(Ok(())).is_ok());
        let day = event(
            &mut response,
            json!({
                "type": "block_fragment", "date": "2026-12-01",
                "part": 1, "last": true, "content": last
            }),
        )
        .unwrap();
        assert_eq!(day.blocks, [block]);
        assert!(
            matches!(response.finish(Ok(())), Err(ResponsError::Network(error))
            if error.reason == NetworkReason::InvalidResponse && error.outcome == Outcome::Unknown)
        );
    }

    #[test]
    fn streaming_conflict_retains_service_error() {
        let mut response = Response::default();
        event(
            &mut response,
            json!({
                "type": "failed", "status": 409,
                "code": "daily-block-conflict", "message": "日记已修改"
            }),
        );
        assert!(
            matches!(response.finish(Ok(())), Err(ResponsError::Services(error))
            if error.status == 409 && error.code == "daily-block-conflict")
        );
    }

    #[test]
    fn query_keeps_repeated_filters_and_raw_values() {
        let request = Query {
            from: Some("2026-12-01".into()),
            to: Some("2026-12-03".into()),
            tag: vec!["health".into(), "日记".into()],
            local_tag: vec!["运动".into()],
            property: vec!["HEALTH_RECORD_TYPE=exercise".into(), "NOTE=".into()],
            r#where: Some("tag:health AND NOT prop:ARCHIVED".into()),
            title: Some("训练|散步".into()),
            body: Some("步行 & 休息".into()),
            fixed_strings: true,
            ignore_case: false,
            tasks: true,
            state: vec!["TODO".into(), "DONE".into()],
        }
        .into_request();

        assert_eq!(request.method, Method::GET);
        assert_eq!(request.path, "/doc/daily/blocks");
        assert!(request.body.is_none());
        let query: Vec<_> = request
            .query
            .iter()
            .map(|parameter| (parameter.name.as_str(), parameter.value.as_str()))
            .collect();
        assert_eq!(
            query,
            [
                ("from", "2026-12-01"),
                ("to", "2026-12-03"),
                ("tag", "health"),
                ("tag", "日记"),
                ("local_tag", "运动"),
                ("property", "HEALTH_RECORD_TYPE=exercise"),
                ("property", "NOTE="),
                ("state", "TODO"),
                ("state", "DONE"),
                ("where", "tag:health AND NOT prop:ARCHIVED"),
                ("title", "训练|散步"),
                ("body", "步行 & 休息"),
                ("fixed_strings", "true"),
                ("tasks", "true"),
            ]
        );
    }

    #[test]
    fn query_without_dates_keeps_filters() {
        let request = Query {
            local_tag: vec!["health".into()],
            ..Query::default()
        }
        .into_request();

        assert_eq!(request.query.len(), 1);
        assert_eq!(request.query[0].name, "local_tag");
        assert_eq!(request.query[0].value, "health");
    }

    #[test]
    fn update_preserves_org_fields_and_builds_a_single_date_segment() {
        let raw_block = json!({
            "title": "健康指标",
            "tags": ["health"],
            "properties": {"HEALTH_RECORD_TYPE": "metric", "NOTE": ""},
            "content": ":HEALTH_META:\n:END:\n| 体重 | 68.4 kg |\n"
        });
        let mut response = Response::default();
        let event = serde_json::from_value(json!({
            "event": "daily",
            "data": {"type": "blocks", "date": "2026-12-01", "blocks": [raw_block.clone()]}
        }))
        .unwrap();
        let day = response.receive(SseUpdate::Event(event)).unwrap();
        let update = Update {
            blocks: day.blocks.clone(),
            previous_blocks: Some(day.blocks),
        };
        let request = update.clone().into_request(&day.date).unwrap();

        assert_eq!(request.method, Method::PATCH);
        assert_eq!(request.path, "/doc/daily/2026-12-01/blocks");
        assert!(request.query.is_empty());
        let RequestBody::Json(body) = request.body.unwrap() else {
            panic!("Update 请求体应为 JSON");
        };
        assert_eq!(
            body,
            json!({"blocks": [raw_block.clone()], "previous_blocks": [raw_block.clone()]})
        );
        assert!(update.into_request("../article").is_err());
        let update = Update {
            blocks: vec![serde_json::from_value(raw_block.clone()).unwrap()],
            previous_blocks: None,
        };
        assert_eq!(
            serde_json::to_value(update).unwrap(),
            json!({"blocks": [raw_block]})
        );
    }
}
