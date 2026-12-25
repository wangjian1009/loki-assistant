use std::{future::Future, sync::Arc, time::Duration};

#[cfg(feature = "assistant_private")]
use loki_service_proxy::dy::{
    Collection as RustDyCollection, DyLibrary as RustDy, DySubscription as RustDySubscription,
    Playback as RustDyPlayback,
};
use loki_service_proxy::{
    alert::{Alert as RustAlert, AlertStatusChanged},
    download::{Download as RustDownload, DownloadHandle as RustDownloadHandle, DownloadProgress},
    password::{CreateEntryRequest as RustCreateEntryRequest, OtpParameters as RustOtpParameters},
};
use napi_derive_ohos::napi;
use napi_ohos::{
    Env, Error, Result, Status,
    bindgen_prelude::{FnArgs, Function, Object, Promise, PromiseRaw, Uint8Array, spawn},
    threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    Workspace as RustWorkspace, WorkspaceOptions as RustWorkspaceOptions,
    agent_conversations::{ConversationObserver, ConversationRange, ConversationSubscriptions},
    agent_shell::{AgentShell as RustAgentShell, AgentShellSession},
    agent_shell_attachments::{AttachmentCache, CachedAttachment, DraftUploadFile},
    health::{
        BleAdvertisement as RustBleAdvertisement, DeviceRecord, DeviceRegistration,
        DeviceScan as RustDeviceScan, DeviceTransport, DiarySyncProgress, DiarySyncSummary,
        Health as RustHealth, HealthStepTotal, MedicationConfigRecord, MedicationDay,
        MedicationPlan, MedicationRecord, Metric, MetricRecord, MetricTrend,
        Reading as RustReading, RecordQuery as RustRecordQuery, ScheduledMedication,
        SessionAction as RustSessionAction, WorkoutRecord,
        detect_device_type as rust_detect_device_type, device::DeviceSessionHandle,
        device_transport as rust_device_transport,
    },
    mail::{Mail as RustMail, MailStatusChanged},
    network::{
        HeaderField, InvalidRequestReason, Network as RustNetwork, QueryParameter,
        RequestHandle as RustRequestHandle, RequestOptions as RustRequestOptions, ResponsError,
        ServiceRequest as RustServiceRequest,
    },
    password::{NewPasswordEntry, Password as RustPassword, gpg},
    rss::{Rss as RustRss, RssReader as RustRssReader},
    service_proxy::StatusSubscription as RustStatusSubscription,
    slack::{Slack as RustSlack, SlackStatusChanged},
    workspace::ServiceConfiguration,
    xbloom::{NewBrewLog, Xbloom as RustXbloom, XbloomError, XbloomResult},
};

fn js_value(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| Error::from_reason(error.to_string()))
}

fn forward_download_progress(
    on_progress: Function<'_, Value, ()>,
) -> Result<impl FnMut(DownloadProgress) + Send + 'static> {
    let callback = on_progress
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    Ok(move |progress| {
        if let Ok(value) = js_value(progress) {
            callback.call(value, NonBlocking);
        }
    })
}

fn forward_request<T: Serialize + Send + 'static>(
    request: impl Future<Output = std::result::Result<T, ResponsError>> + Send + 'static,
    on_success: Function<'_, Value, ()>,
    on_error: Function<'_, Value, ()>,
) -> Result<()> {
    let on_success = on_success
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    let on_error = on_error
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    spawn(async move {
        match request.await {
            Ok(data) => {
                if let Ok(data) = js_value(data) {
                    on_success.call(data, NonBlocking);
                }
            }
            Err(error) => {
                if let Ok(error) = js_value(error) {
                    on_error.call(error, NonBlocking);
                }
            }
        }
    });
    Ok(())
}

#[napi(ts_return_type = "Promise<MailContent | null>")]
pub async fn preview_mail(source: Uint8Array) -> Result<Value> {
    blocking(move || Ok(crate::mail_preview::preview(&source)))
        .await
        .and_then(js_value)
}

#[napi]
pub async fn read_mail_attachment(source: Uint8Array, index: u32) -> Result<Uint8Array> {
    blocking(move || {
        crate::mail_preview::attachment(&source, index).ok_or_else(|| "无法读取邮件附件".into())
    })
    .await
    .map(Uint8Array::new)
}

#[napi]
pub fn render_document(source: String, format: String) -> String {
    match format.as_str() {
        "org" => loki_org_parser::org(&source),
        "markdown" => loki_org_parser::markdown(&source),
        _ => loki_org_parser::render(&source),
    }
}

fn typed_result<T>(env: Env, result: std::result::Result<T, ResponsError>) -> Result<T> {
    result.map_err(
        |error| match js_value(error).and_then(|value| env.throw(value)) {
            Ok(()) => Error::new(Status::PendingException, ""),
            Err(error) => error,
        },
    )
}

async fn blocking<T: Send + 'static>(
    action: impl FnOnce() -> std::result::Result<T, String> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(action)
        .await
        .map_err(|error| Error::from_reason(error.to_string()))?
        .map_err(Error::from_reason)
}

#[napi(object)]
pub struct WorkspaceOptions {
    pub directory: String,
}

#[napi]
pub struct Workspace {
    inner: Arc<RustWorkspace>,
    agent_attachments: Arc<AttachmentCache>,
}

#[napi]
impl Workspace {
    #[napi(factory)]
    pub async fn open(options: WorkspaceOptions) -> Result<Self> {
        blocking(move || {
            let inner = RustWorkspace::open(RustWorkspaceOptions::new(options.directory))?;
            Ok(Self {
                inner: Arc::new(inner),
                agent_attachments: Arc::new(AttachmentCache::new()?),
            })
        })
        .await
    }

    #[napi]
    pub fn network(&self) -> Network {
        Network {
            inner: self.inner.network(),
        }
    }

    #[napi]
    pub fn reader(&self) -> Reader {
        Reader {
            inner: self.inner.reader(),
        }
    }

    #[napi]
    pub fn archive(&self) -> Archive {
        Archive {
            inner: self.inner.archive(),
        }
    }

    #[napi]
    pub fn xbloom(&self, directory: String) -> Result<Xbloom> {
        self.inner
            .xbloom(directory.into())
            .map(|inner| Xbloom { inner })
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn health(&self) -> Health {
        Health {
            inner: self.inner.health(),
        }
    }

    #[napi]
    pub fn mail(&self) -> Mail {
        Mail {
            inner: self.inner.mail(),
        }
    }

    #[napi]
    pub fn rss(&self) -> Rss {
        Rss {
            inner: self.inner.rss(),
        }
    }

    #[napi]
    pub fn download(&self) -> Download {
        Download {
            inner: self.inner.download(),
        }
    }

    #[napi]
    pub fn alert(&self) -> Alert {
        Alert {
            inner: self.inner.alert(),
        }
    }

    #[napi]
    pub fn slack(&self) -> Slack {
        Slack {
            inner: self.inner.slack(),
        }
    }

    #[napi]
    pub async fn password(&self) -> Result<Password> {
        let workspace = self.inner.clone();
        blocking(move || {
            Ok(Password {
                inner: workspace.password(),
            })
        })
        .await
    }

    #[napi]
    pub fn agent_shell(&self) -> AgentShell {
        AgentShell {
            inner: Arc::new(self.inner.agent_shell()),
            attachments: self.agent_attachments.clone(),
            conversations: self.inner.agent_conversations(),
        }
    }

    #[napi(ts_return_type = "ApplicationData")]
    pub fn load_state(&self) -> Result<Value> {
        js_value(self.inner.load_state())
    }

    #[napi(ts_args_type = "state: Object")]
    pub async fn save_state(&self, state: Map<String, Value>) -> Result<()> {
        let workspace = self.inner.clone();
        blocking(move || workspace.save_state(state)).await
    }

    #[napi]
    pub fn set_local_network_available(&self, available: bool) {
        self.inner.set_local_network_available(available);
    }

    #[napi]
    pub fn reconnect(&self) {
        self.inner.reconnect();
    }

    #[napi(ts_args_type = "changed: (snapshot: StatusSnapshot) => void")]
    pub fn watch_status(&self, changed: Function<'_, Value, ()>) -> Result<StatusSubscription> {
        subscribe(changed, |changed| self.inner.watch_status(changed))
    }

    #[napi(ts_args_type = "path: string, methods: string[], dispatch: HttpDispatch")]
    pub fn register_http_route(
        &self,
        path: String,
        methods: Vec<String>,
        dispatch: Function<'_, FnArgs<(String, String, String)>, ()>,
    ) -> Result<()> {
        let dispatch = dispatch
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        self.inner
            .register_http_route(
                &path,
                &methods,
                Box::new(move |id, method, body| {
                    dispatch.call(
                        (id.to_string(), method.to_owned(), body.to_owned()).into(),
                        NonBlocking,
                    ) == Status::Ok
                }),
            )
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn start_http_server(&self, port: u16) -> Result<String> {
        self.inner
            .start_http_server(port)
            .map(|address| address.to_string())
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn respond_http(&self, id: String, status: u16, body: String) -> Result<()> {
        let id = id
            .parse()
            .map_err(|_| Error::from_reason("调试 HTTP 请求编号无效"))?;
        self.inner.respond_http(id, status, &body);
        Ok(())
    }

    #[napi]
    pub async fn stop_http_server(&self) {
        self.inner.stop_http_server().await;
    }

    #[napi(ts_args_type = "configuration: ServiceConfiguration")]
    pub fn set_service(&self, env: Env, configuration: Value) -> Result<()> {
        let configuration: std::result::Result<ServiceConfiguration, _> =
            serde_json::from_value(configuration)
                .map_err(|_| InvalidRequestReason::InvalidService.into());
        typed_result(
            env,
            configuration.and_then(|configuration| self.inner.set_service(configuration)),
        )
    }

    #[napi]
    pub fn clear_service(&self) {
        self.inner.clear_service();
    }

    #[napi(ts_return_type = "ServiceState | null")]
    pub fn service(&self) -> Result<Value> {
        js_value(self.inner.service())
    }

    #[napi(ts_return_type = "Invitation")]
    pub fn parse_invitation(&self, env: Env, payload: String) -> Result<Value> {
        js_value(typed_result(env, self.inner.parse_invitation(&payload))?)
    }

    #[napi]
    pub async fn shutdown(&self) -> Result<()> {
        let workspace = self.inner.clone();
        workspace.begin_stop();
        blocking(move || {
            workspace.shutdown();
            Ok(())
        })
        .await
    }
}

#[napi]
pub struct Health {
    inner: RustHealth,
}

/// 查询条件的跨语言形态。日期为 YYYY-MM-DD 字符串，绑定层解析为 Rust 侧的 NaiveDate。
#[napi(object)]
pub struct RecordQuery {
    pub metric: Option<Metric>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub per_metric_limit: Option<u32>,
}

fn parse_date(value: Option<String>) -> Result<Option<chrono::NaiveDate>> {
    match value {
        Some(text) => chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| Error::from_reason(format!("日期格式无效：{text}"))),
        None => Ok(None),
    }
}

#[napi]
impl Health {
    #[napi]
    pub async fn write(&self, huawei_open_id: String, totals: Vec<HealthStepTotal>) -> Result<u32> {
        let inner = self.inner.clone();
        blocking(move || inner.write(&huawei_open_id, totals)).await
    }

    #[napi]
    pub async fn query(&self, query: RecordQuery) -> Result<Vec<MetricRecord>> {
        let query = RustRecordQuery {
            metric: query.metric,
            from: parse_date(query.from)?,
            to: parse_date(query.to)?,
            per_metric_limit: query.per_metric_limit,
        };
        let inner = self.inner.clone();
        blocking(move || inner.query(query)).await
    }

    #[napi]
    pub async fn trends(&self) -> Result<Vec<MetricTrend>> {
        let inner = self.inner.clone();
        blocking(move || inner.trends()).await
    }

    #[napi]
    pub async fn workouts(&self) -> Result<Vec<WorkoutRecord>> {
        let inner = self.inner.clone();
        blocking(move || inner.workouts()).await
    }

    #[napi]
    pub async fn register_pillbox(&self, serial: String) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.register_pillbox(&serial)).await
    }

    #[napi]
    pub async fn medication_plans(&self) -> Result<Vec<MedicationPlan>> {
        let inner = self.inner.clone();
        blocking(move || inner.medication_plans()).await
    }

    #[napi]
    pub async fn save_medication_plan(&self, plan: MedicationPlan) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.save_medication_plan(plan)).await
    }

    #[napi]
    pub async fn clear_medication_plan(&self, device: String, compartment: u32) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.clear_medication_plan(&device, compartment)).await
    }

    #[napi]
    pub async fn scheduled_medications(&self) -> Result<Vec<ScheduledMedication>> {
        let inner = self.inner.clone();
        blocking(move || inner.scheduled_medications()).await
    }

    #[napi]
    pub async fn medication_configuration(&self) -> Result<Vec<MedicationConfigRecord>> {
        let inner = self.inner.clone();
        blocking(move || inner.medication_configuration()).await
    }

    #[napi]
    pub fn new_medication_configuration(&self) -> MedicationConfigRecord {
        self.inner.new_medication_configuration()
    }

    #[napi]
    pub async fn save_medication_configuration(
        &self,
        original: Vec<MedicationConfigRecord>,
        records: Vec<MedicationConfigRecord>,
    ) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.save_medication_configuration(&original, &records)).await
    }

    #[napi]
    pub async fn medication_day(&self) -> Result<MedicationDay> {
        let inner = self.inner.clone();
        blocking(move || inner.medication_day()).await
    }

    #[napi]
    pub async fn confirm_medication(&self, date: String, time: String) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || inner.confirm_medication(&date, &time)).await
    }

    #[napi]
    pub async fn medication_records(&self) -> Result<Vec<MedicationRecord>> {
        let inner = self.inner.clone();
        blocking(move || inner.medication_records()).await
    }

    #[napi]
    pub async fn pending_count(&self) -> Result<u32> {
        let inner = self.inner.clone();
        blocking(move || inner.pending_count()).await
    }

    #[napi(
        ts_args_type = "full: boolean, progress: (update: DiarySyncProgress) => void",
        ts_return_type = "Promise<DiarySyncSummary>"
    )]
    pub fn sync_diary<'env>(
        &self,
        env: &'env Env,
        full: bool,
        progress: Function<'_, DiarySyncProgress, ()>,
    ) -> Result<PromiseRaw<'env, DiarySyncSummary>> {
        let progress = progress
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let inner = self.inner.clone();
        env.spawn_future(async move {
            inner
                .sync_diary(full, move |update| {
                    progress.call(update, NonBlocking);
                })
                .await
                .map_err(Error::from_reason)
        })
    }

    #[napi]
    pub async fn bind_device(&self, registration: DeviceRegistration) -> Result<DeviceRecord> {
        let inner = self.inner.clone();
        blocking(move || inner.bind_device(registration)).await
    }

    #[napi]
    pub async fn devices(&self) -> Result<Vec<DeviceRecord>> {
        let inner = self.inner.clone();
        blocking(move || inner.devices()).await
    }

    #[napi]
    pub async fn start_device_session(&self, device_id: String) -> Result<HealthDeviceSession> {
        let inner = self.inner.clone();
        blocking(move || {
            let session = inner.start_device_session(&device_id)?;
            DeviceSessionHandle::new(session).map(|inner| HealthDeviceSession { inner })
        })
        .await
    }
}

/// 平台 BLE 扫描回调收到的一条广播。
#[napi(object)]
pub struct BleAdvertisement {
    pub device_id: String,
    pub name: Option<String>,
    pub rssi: i32,
    pub data: Uint8Array,
}

/// 本轮扫描发现的设备，设备类型取已注册协议的键。
#[napi(object)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub name: Option<String>,
    pub rssi: i32,
    pub device_type: Option<String>,
    /// 协议定义的设备稳定身份，尚未匹配到协议时为空。
    pub stable_id: Option<String>,
}

/// 一轮扫描的设备列表。
#[napi]
pub struct DeviceScan {
    inner: RustDeviceScan,
}

#[napi]
impl DeviceScan {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            inner: RustDeviceScan::new(),
        }
    }

    /// 合并本批广播，按首次发现顺序返回本轮扫描的设备列表。
    #[napi]
    pub fn ingest(&mut self, batch: Vec<BleAdvertisement>) -> Vec<DiscoveredDevice> {
        let batch = batch
            .into_iter()
            .map(|advertisement| RustBleAdvertisement {
                device_id: advertisement.device_id,
                name: advertisement.name,
                rssi: advertisement.rssi,
                data: advertisement.data.to_vec(),
            })
            .collect();
        self.inner
            .ingest(batch)
            .into_iter()
            .map(|device| DiscoveredDevice {
                device_id: device.device_id,
                name: device.name,
                rssi: device.rssi,
                device_type: device.device_type.map(|kind| kind.as_str().to_owned()),
                stable_id: device.stable_id,
            })
            .collect()
    }
}

/// 依据广播名识别测量设备类型键，未匹配到已注册协议时返回空串。
#[napi]
pub fn detect_device_type(advertised_name: String) -> String {
    rust_detect_device_type(&advertised_name)
        .unwrap_or_default()
        .to_owned()
}

/// 按设备类型键取 BLE 传输参数。类型未注册时报错。
#[napi]
pub fn device_transport(device_type: String) -> Result<DeviceTransport> {
    rust_device_transport(&device_type)
        .ok_or_else(|| Error::from_reason(format!("不支持的设备类型：{device_type}")))
}

/// 会话下一步动作。`action` 取 `write`、`wait` 或 `done`。
#[napi(object)]
pub struct DeviceStep {
    pub action: String,
    /// `action` 为 write 时待发送的字节，其余情况为空。
    pub payload: Vec<u8>,
}

fn device_step(action: RustSessionAction) -> DeviceStep {
    match action {
        RustSessionAction::Write(payload) => DeviceStep {
            action: "write".to_owned(),
            payload,
        },
        RustSessionAction::Wait => DeviceStep {
            action: "wait".to_owned(),
            payload: Vec::new(),
        },
        RustSessionAction::Done => DeviceStep {
            action: "done".to_owned(),
            payload: Vec::new(),
        },
    }
}

/// 一条已解码的设备读数。`measured_at_ms` 为空表示设备未提供测量时刻。
#[napi(object)]
pub struct DeviceReading {
    pub measurement_id: String,
    pub metric: String,
    pub measured_at_ms: Option<i64>,
    pub value_scaled: i64,
    pub original_value: String,
    pub original_unit: String,
}

fn device_reading(reading: &RustReading) -> DeviceReading {
    DeviceReading {
        measurement_id: reading.measurement_id.clone(),
        metric: reading.metric.as_str().to_owned(),
        measured_at_ms: reading.measured_at_ms,
        value_scaled: reading.value_scaled,
        original_value: reading.original_value.clone(),
        original_unit: reading.original_unit.clone(),
    }
}

/// 一次测量设备同步会话。协议时序、帧缓冲与记录归属均在 Rust 侧闭合，
/// 调用方只按 `step` 收发字节，结束后调用 `commit` 入库。
#[napi]
pub struct HealthDeviceSession {
    inner: DeviceSessionHandle,
}

#[napi]
impl HealthDeviceSession {
    #[napi]
    pub fn device(&self) -> Result<DeviceRecord> {
        self.inner.device().map_err(Error::from_reason)
    }

    #[napi]
    pub fn step(&self) -> Result<DeviceStep> {
        self.inner
            .step()
            .map(device_step)
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn feed(&self, bytes: Uint8Array) -> Result<Vec<DeviceReading>> {
        let readings = self
            .inner
            .feed(bytes.to_vec())
            .map_err(Error::from_reason)?;
        Ok(readings.iter().map(device_reading).collect())
    }

    #[napi]
    pub fn readings(&self) -> Result<Vec<DeviceReading>> {
        let readings = self.inner.readings().map_err(Error::from_reason)?;
        Ok(readings.iter().map(device_reading).collect())
    }

    #[napi]
    pub async fn commit(&self) -> Result<u32> {
        self.inner.commit().await.map_err(Error::from_reason)
    }
}

#[napi]
pub struct Archive {
    inner: crate::archive::Archive,
}

#[napi]
pub struct ArchiveWatch {
    inner: crate::archive::ArchiveWatch,
}

#[napi]
impl ArchiveWatch {
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

#[napi]
impl Archive {
    #[napi]
    pub async fn enqueue_text(&self, name: String, text: String, received_at: i64) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || {
            inner
                .enqueue_text(name, text, received_at)
                .map_err(|error| error.to_string())
        })
        .await
    }

    #[napi]
    pub async fn enqueue_file(&self, name: String, fd: i32, received_at: i64) -> Result<()> {
        let inner = self.inner.clone();
        blocking(move || {
            inner
                .enqueue_file(name, fd, received_at)
                .map_err(|error| error.to_string())
        })
        .await
    }

    #[napi]
    pub async fn pending(&self) -> Result<u32> {
        let inner = self.inner.clone();
        blocking(move || inner.pending().map_err(|error| error.to_string())).await
    }

    #[napi(ts_args_type = "changed: (snapshot: ArchiveSnapshot) => void")]
    pub fn watch(&self, changed: Function<'_, Value, ()>) -> Result<ArchiveWatch> {
        let changed = changed
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        Ok(ArchiveWatch {
            inner: self.inner.watch(move |snapshot| {
                js_value(snapshot).is_ok_and(|value| changed.call(value, NonBlocking) == Status::Ok)
            }),
        })
    }

    #[napi(
        ts_args_type = "endpointId: string, name: string, onProgress: (received: number, total: number | null) => void, onSuccess: (content: Uint8Array) => void, onError: (error: ResponsError) => void"
    )]
    pub fn preview(
        &self,
        endpoint_id: String,
        name: String,
        on_progress: Function<'_, FnArgs<(u32, Option<u32>)>, ()>,
        on_success: Function<'_, Uint8Array, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let on_progress = on_progress
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let on_success = on_success
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let on_error = on_error
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let archive = self.inner.clone();
        spawn(async move {
            match archive
                .preview(&endpoint_id, &name, move |received, total| {
                    // HTTP 响应体由传输层限制在 4 MiB 内。
                    on_progress.call(
                        (
                            received as u32,
                            total.and_then(|value| u32::try_from(value).ok()),
                        )
                            .into(),
                        NonBlocking,
                    );
                })
                .await
            {
                Ok(content) => {
                    on_success.call(Uint8Array::new(content), NonBlocking);
                }
                Err(error) => {
                    if let Ok(error) = js_value(error) {
                        on_error.call(error, NonBlocking);
                    }
                }
            }
        });
        Ok(())
    }

    #[napi(
        ts_args_type = "endpointId: string, name: string, onSuccess: () => void, onError: (error: ResponsError) => void"
    )]
    pub fn delete(
        &self,
        endpoint_id: String,
        name: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let archive = self.inner.clone();
        forward_request(
            async move { archive.delete(&endpoint_id, &name).await },
            on_success,
            on_error,
        )
    }

    #[napi]
    pub fn resume(&self) {
        self.inner.resume();
    }

    #[napi]
    pub fn refresh(&self) {
        self.inner.refresh();
    }
}

#[napi]
pub struct Network {
    inner: Arc<RustNetwork>,
}

#[napi]
impl Network {
    #[napi(
        ts_args_type = "request: ServiceRequest, options: RequestOptions, onSuccess: (response: ServiceResponse) => void, onError: (error: ResponsError) => void"
    )]
    pub fn request(
        &self,
        request: Object<'_>,
        options: RequestOptions,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<RequestHandle> {
        let on_success = on_success
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let on_error = on_error
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let Some(request) = parse_request(request)? else {
            on_error.call(
                js_value(ResponsError::from(InvalidRequestReason::InvalidMethod))?,
                NonBlocking,
            );
            return Ok(RequestHandle { inner: None });
        };
        let handle = self.inner.request::<Value, _, _>(
            request,
            RustRequestOptions {
                timeout: Duration::from_millis(u64::from(options.timeout_ms)),
            },
            move |response| {
                let response = serde_json::json!({
                    "request_id": response.request_id,
                    "status": response.status.as_u16(),
                    "headers": response.headers,
                    "data": response.data,
                    "generation": response.generation
                });
                on_success.call(response, NonBlocking);
            },
            move |error| {
                if let Ok(error) = js_value(error) {
                    on_error.call(error, NonBlocking);
                }
            },
        );
        Ok(RequestHandle {
            inner: Some(handle),
        })
    }
}

fn parse_request(request: Object<'_>) -> Result<Option<RustServiceRequest>> {
    let method = request
        .get::<String>("method")?
        .and_then(|method| method.parse().ok());
    let Some(method) = method else {
        return Ok(None);
    };
    let path: String = request
        .get("path")?
        .ok_or_else(|| Error::from_reason("请求路径无效"))?;
    let query: Vec<Query> = request.get("query")?.unwrap_or_default();
    let headers: Vec<Header> = request.get("headers")?.unwrap_or_default();
    Ok(Some(RustServiceRequest {
        method,
        path,
        query: query
            .into_iter()
            .map(|item| QueryParameter {
                name: item.name,
                value: item.value,
            })
            .collect(),
        headers: headers
            .into_iter()
            .map(|item| HeaderField {
                name: item.name,
                value: item.value,
            })
            .collect(),
        body: request.get("body")?,
    }))
}

#[napi(object, js_name = "QueryParameter")]
pub struct Query {
    pub name: String,
    pub value: String,
}

#[napi(object, js_name = "HeaderField")]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[napi(object)]
pub struct RequestOptions {
    #[napi(js_name = "timeout_ms")]
    pub timeout_ms: u32,
}

#[napi]
pub struct RequestHandle {
    inner: Option<RustRequestHandle>,
}

#[napi]
impl RequestHandle {
    #[napi]
    pub fn cancel(&self) {
        if let Some(handle) = &self.inner {
            handle.cancel();
        }
    }
}

#[napi]
pub struct DownloadHandle {
    inner: RustDownloadHandle,
}

#[napi]
impl DownloadHandle {
    #[napi]
    pub fn cancel(&mut self) {
        self.inner.cancel();
    }
}

#[napi]
pub struct Download {
    inner: RustDownload,
}

#[napi]
impl Download {
    #[napi(
        ts_args_type = "downloadId: string, destination: string, onProgress: (progress: DownloadProgress) => void, onSuccess: (file: DownloadedFile) => void, onError: (error: DownloadError) => void"
    )]
    pub fn download_to_file(
        &self,
        download_id: String,
        destination: String,
        on_progress: Function<'_, Value, ()>,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<DownloadHandle> {
        let on_progress = forward_download_progress(on_progress)?;
        let on_success = on_success
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let on_error = on_error
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let handle = self.inner.download_to_file(
            download_id,
            destination.into(),
            on_progress,
            move |file| {
                if let Ok(value) = js_value(file) {
                    on_success.call(value, NonBlocking);
                }
            },
            move |error| {
                if let Ok(value) = js_value(error) {
                    on_error.call(value, NonBlocking);
                }
            },
        );
        Ok(DownloadHandle { inner: handle })
    }
}

// napi 宏按 impl 块整体展开，块内单个方法上的 cfg 会留下悬空的回调注册，
// 所以 Dy 入口单独成一个 impl 块，public 变体下整块不参与编译。
#[cfg(feature = "assistant_private")]
#[napi]
impl Workspace {
    #[napi]
    pub async fn dy(&self) -> Result<Dy> {
        let workspace = self.inner.clone();
        blocking(move || {
            Ok(Dy {
                inner: workspace.dy_library(),
            })
        })
        .await
    }
}

#[cfg(feature = "assistant_private")]
#[napi]
pub struct Dy {
    inner: RustDy,
}

#[cfg(feature = "assistant_private")]
#[napi]
pub struct DyPlayback {
    inner: RustDyPlayback,
}

#[cfg(feature = "assistant_private")]
#[napi]
impl DyPlayback {
    #[napi]
    pub fn url(&self) -> String {
        self.inner.url().to_owned()
    }

    #[napi]
    pub fn server_error(&self) -> Option<String> {
        self.inner.server_error()
    }

    #[napi]
    pub fn close(&self) {
        self.inner.close();
    }
}

#[cfg(feature = "assistant_private")]
#[napi]
pub struct DyCollection {
    inner: RustDyCollection,
}

#[cfg(feature = "assistant_private")]
#[napi]
pub struct DyCollectionSubscription {
    inner: RustDySubscription,
}

#[cfg(feature = "assistant_private")]
#[napi]
impl DyCollectionSubscription {
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

#[cfg(feature = "assistant_private")]
fn subscribe_dy<T: Serialize + 'static>(
    changed: Function<'_, Value, ()>,
    subscribe: impl FnOnce(Box<dyn FnMut(T) -> bool + Send>) -> RustDySubscription,
) -> Result<DyCollectionSubscription> {
    let changed = changed
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    Ok(DyCollectionSubscription {
        inner: subscribe(Box::new(move |value| {
            js_value(value).is_ok_and(|value| changed.call(value, NonBlocking) == Status::Ok)
        })),
    })
}

#[cfg(feature = "assistant_private")]
#[napi]
impl DyCollection {
    #[napi(ts_return_type = "DyCollectionSnapshot")]
    pub fn snapshot(&self) -> Result<Value> {
        js_value(self.inner.snapshot())
    }

    #[napi(ts_args_type = "changed: (snapshot: DyCollectionSnapshot) => void")]
    pub fn subscribe(&self, changed: Function<'_, Value, ()>) -> Result<DyCollectionSubscription> {
        subscribe_dy(changed, |changed| self.inner.subscribe(changed))
    }

    #[napi(ts_args_type = "viewport: DyViewport")]
    pub fn set_viewport(&self, viewport: Value) -> Result<()> {
        self.inner.set_viewport(
            serde_json::from_value(viewport)
                .map_err(|error| Error::from_reason(error.to_string()))?,
        );
        Ok(())
    }

    #[napi]
    pub fn forward_scroll(&self) {
        self.inner.forward_scroll();
    }

    #[napi]
    pub fn settle(&self) -> Result<()> {
        self.inner.settle().map_err(Error::from_reason)
    }

    #[napi]
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.set_enabled(enabled);
    }

    #[napi]
    pub fn set_favorite(&self, favorite: bool) -> Result<()> {
        self.inner
            .set_favorite(favorite)
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn retry(&self) {
        self.inner.retry();
    }
}

#[cfg(feature = "assistant_private")]
#[napi]
impl Dy {
    #[napi(ts_return_type = "DyCollectionsSnapshot")]
    pub fn collections(&self) -> Result<Value> {
        js_value(self.inner.collections())
    }

    #[napi(ts_args_type = "key: DyCollectionKey")]
    pub fn open_collection(&self, key: Value) -> Result<DyCollection> {
        self.inner
            .open_collection(
                serde_json::from_value(key)
                    .map_err(|error| Error::from_reason(error.to_string()))?,
            )
            .map(|inner| DyCollection { inner })
            .map_err(Error::from_reason)
    }

    #[napi(ts_args_type = "changed: () => void")]
    pub fn subscribe(&self, changed: Function<'_, Value, ()>) -> Result<DyCollectionSubscription> {
        subscribe_dy(changed, |changed| self.inner.subscribe(changed))
    }

    #[napi]
    pub fn online(&self) -> bool {
        self.inner.online()
    }

    #[napi]
    pub async fn open_playback(&self, video_id: String) -> Result<DyPlayback> {
        self.inner
            .open_playback(&video_id)
            .await
            .map(|inner| DyPlayback { inner })
            .map_err(Error::from_reason)
    }

    #[napi(ts_return_type = "DyOfflineLibrary")]
    pub fn offline_videos(&self) -> Result<Value> {
        js_value(self.inner.offline_videos())
    }

    #[napi]
    pub fn import_downloads(&self, contents: String) -> Result<()> {
        self.inner
            .import_downloads(&contents)
            .map_err(Error::from_reason)
    }

    #[napi]
    pub fn download(&self, id: String) -> Result<()> {
        self.inner.download(&id).map_err(Error::from_reason)
    }

    #[napi]
    pub fn retry_download(&self, id: String) -> Result<()> {
        self.inner.retry_download(&id).map_err(Error::from_reason)
    }

    #[napi]
    pub fn cancel_download(&self, id: String) {
        self.inner.cancel_download(&id);
    }

    #[napi]
    pub fn delete_download(&self, id: String) -> Result<()> {
        self.inner.delete_download(&id).map_err(Error::from_reason)
    }
}

#[napi]
pub struct Mail {
    inner: RustMail,
}

#[napi]
impl Mail {
    #[napi]
    pub fn start_sync(&self, env: Env, endpoint: String) -> Result<()> {
        typed_result(env, self.inner.start_sync(&endpoint))
    }

    #[napi(
        ts_args_type = "endpointId: string, messageId: string, onSuccess: (message: Uint8Array) => void, onError: (error: ResponsError) => void"
    )]
    pub fn message(
        &self,
        endpoint_id: String,
        message_id: String,
        on_success: Function<'_, Uint8Array, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let on_success = on_success
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let on_error = on_error
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let mail = self.inner.clone();
        spawn(async move {
            match mail.message(&endpoint_id, &message_id).await {
                Ok(bytes) => {
                    on_success.call(Uint8Array::new(bytes), NonBlocking);
                }
                Err(error) => {
                    if let Ok(error) = js_value(error) {
                        on_error.call(error, NonBlocking);
                    }
                }
            }
        });
        Ok(())
    }

    #[napi(
        ts_args_type = "endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void"
    )]
    pub fn mark_read(
        &self,
        endpoint_id: String,
        message_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let mail = self.inner.clone();
        forward_request(
            async move { mail.mark_read(&endpoint_id, &message_id).await },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void"
    )]
    pub fn archive(
        &self,
        endpoint_id: String,
        message_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let mail = self.inner.clone();
        forward_request(
            async move { mail.archive(&endpoint_id, &message_id).await },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void"
    )]
    pub fn trash(
        &self,
        endpoint_id: String,
        message_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let mail = self.inner.clone();
        forward_request(
            async move { mail.trash(&endpoint_id, &message_id).await },
            on_success,
            on_error,
        )
    }

    #[napi(ts_args_type = "changed: (snapshot: MailStatusChanged) => void")]
    pub fn watch_status(&self, changed: Function<'_, Value, ()>) -> Result<StatusSubscription> {
        subscribe::<MailStatusChanged>(changed, |changed| self.inner.watch_status(changed))
    }
}

#[napi]
pub struct Rss {
    inner: RustRss,
}

#[napi]
impl Rss {
    #[napi(ts_args_type = "changed: (snapshot: RssReaderSnapshot) => void")]
    pub fn open_reader(&self, changed: Function<'_, Value, ()>) -> Result<RssReader> {
        let changed = changed
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        Ok(RssReader {
            inner: self.inner.open_reader(move |snapshot| {
                js_value(snapshot).is_ok_and(|value| changed.call(value, NonBlocking) == Status::Ok)
            }),
        })
    }
}

#[napi]
pub struct RssReader {
    inner: RustRssReader,
}

#[napi]
impl RssReader {
    #[napi]
    pub fn search(&self, text: String) {
        self.inner.search(text);
    }

    #[napi]
    pub fn toggle_filter(&self) {
        self.inner.toggle_filter();
    }

    #[napi]
    pub fn load_more(&self) {
        self.inner.load_more();
    }

    #[napi]
    pub fn open_article(&self, id: String) {
        self.inner.open_article(id);
    }

    #[napi]
    pub fn close_article(&self) {
        self.inner.close_article();
    }

    #[napi]
    pub fn next_unread(&self) {
        self.inner.next_unread();
    }

    #[napi]
    pub fn toggle_read(&self) {
        self.inner.toggle_read();
    }

    #[napi]
    pub fn translate(&self) {
        self.inner.translate();
    }

    #[napi]
    pub fn show_original(&self) {
        self.inner.show_original();
    }

    #[napi]
    pub fn show_bilingual(&self) {
        self.inner.show_bilingual();
    }

    #[napi]
    pub fn set_automatic_translation(&self, enabled: bool) {
        self.inner.set_automatic_translation(enabled);
    }

    #[napi]
    pub fn mark_all_read(&self) {
        self.inner.mark_all_read();
    }

    #[napi]
    pub fn refresh(&self) {
        self.inner.refresh();
    }

    #[napi]
    pub fn dismiss_failure(&self) {
        self.inner.dismiss_failure();
    }

    #[napi]
    pub fn close(&self) {
        self.inner.close();
    }

    #[napi]
    pub async fn image(&self, id: String, icon: bool) -> Option<String> {
        self.inner.image(id, icon).await
    }
}

#[napi]
pub struct Password {
    inner: RustPassword,
}

#[napi]
impl Password {
    /// 执行一次增量同步（在线操作），报告下载/删除/上传统计与冲突列表。
    #[napi(
        ts_args_type = "endpointId: string, onSuccess: (report: SyncReport) => void, onError: (error: ResponsError) => void"
    )]
    pub fn sync(
        &self,
        endpoint_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let password = self.inner.clone();
        forward_request(
            async move { password.sync(&endpoint_id).await },
            on_success,
            on_error,
        )
    }

    /// 等待电脑导出私钥并解锁，仅向 HUKS 平台适配层返回待包裹材料。
    #[napi(
        ts_args_type = "endpointId: string, passphrase: string | null, pending: () => void",
        ts_return_type = "Promise<PasswordKeyMaterial>"
    )]
    pub fn fetch_key<'env>(
        &self,
        env: &'env Env,
        endpoint_id: String,
        passphrase: Option<String>,
        pending: Function<'_, (), ()>,
    ) -> Result<PromiseRaw<'env, Value>> {
        let pending = pending
            .build_threadsafe_function()
            .callee_handled::<false>()
            .build()?;
        let password = self.inner.clone();
        env.spawn_future(async move {
            let material = password
                .fetch_key(endpoint_id, passphrase, move || {
                    pending.call((), NonBlocking);
                })
                .await
                .map_err(Error::from_reason)?;
            js_value(material)
        })
    }

    /// 用 HUKS 解包出的 armor 私钥与口令解锁内存密钥库。
    #[napi]
    pub async fn unlock_key(&self, armor: String, passphrase: Option<String>) -> Result<()> {
        let password = self.inner.clone();
        blocking(move || password.unlock_key(&armor, passphrase.as_deref())).await
    }

    #[napi]
    pub fn lock(&self) {
        self.inner.lock();
    }

    #[napi(ts_return_type = "KeyState")]
    pub fn key_state(&self) -> Result<Value> {
        js_value(self.inner.key_state())
    }

    #[napi]
    pub fn key_fingerprint(&self) -> Option<String> {
        self.inner.key_fingerprint()
    }

    #[napi]
    pub fn entries(&self) -> Result<Vec<String>> {
        self.inner.entries().map_err(Error::from_reason)
    }

    #[napi(ts_return_type = "PasswordCatalog")]
    pub fn browse(&self, directory: String, query: String) -> Result<Value> {
        js_value(
            self.inner
                .browse(&directory, &query)
                .map_err(Error::from_reason)?,
        )
    }

    #[napi(ts_return_type = "PasswordMatchRow[]")]
    pub fn matches(&self, application: String) -> Result<Value> {
        js_value(
            self.inner
                .matches(&application)
                .map_err(Error::from_reason)?,
        )
    }

    /// 读取并解密单个条目（离线可用，须已解锁私钥）；明文只经此返回值出现。
    #[napi(ts_return_type = "Promise<PasswordEntry>")]
    pub async fn read_entry(&self, file: String) -> Result<Value> {
        let password = self.inner.clone();
        let entry = blocking(move || password.read_entry(&file)).await?;
        js_value(entry)
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn decrypt_to_memory<'env>(
        &self,
        env: &'env Env,
        ciphertext_fd: i32,
        plaintext_fd: i32,
    ) -> Result<PromiseRaw<'env, ()>> {
        let request =
            gpg::DecryptIo::duplicate(ciphertext_fd, plaintext_fd).map_err(Error::from_reason)?;
        let password = self.inner.clone();
        env.spawn_future(async move { blocking(move || password.decrypt_to_memory(request)).await })
    }

    /// 创建新条目：rPGP 加密写入本地镜像并加入待上传队列，下次 sync 推送服务端。
    #[napi(ts_args_type = "request: NewPasswordEntry")]
    pub async fn create_entry(&self, request: Value) -> Result<()> {
        let request: NewPasswordEntry =
            serde_json::from_value(request).map_err(|_| Error::from_reason("创建请求格式无效"))?;
        let password = self.inner.clone();
        blocking(move || password.create_entry(request)).await
    }

    /// 编辑既有条目：重新加密覆盖本地镜像并携带基线 ETag 入待上传队列，
    /// 下次 sync 以 If-Match 条件覆盖上传。
    #[napi(
        ts_args_type = "request: CreateEntryRequest",
        ts_return_type = "Promise<PasswordEntry>"
    )]
    pub async fn update_entry(&self, request: Value) -> Result<Value> {
        let request: RustCreateEntryRequest =
            serde_json::from_value(request).map_err(|_| Error::from_reason("编辑请求格式无效"))?;
        let password = self.inner.clone();
        js_value(blocking(move || password.update_entry(&request)).await?)
    }

    #[napi(ts_return_type = "PendingSummary")]
    pub fn pending(&self) -> Result<Value> {
        js_value(self.inner.pending())
    }

    /// 放弃冲突条目：移出待上传队列并删除本地镜像，下次同步拉回服务端版本。
    #[napi]
    pub fn discard_pending(&self, file: String) -> Result<()> {
        self.inner
            .discard_pending(&file)
            .map_err(Error::from_reason)
    }

    /// 生成 TOTP 验证码（离线可用）；算法不支持或参数无效返回 null。
    #[napi(
        ts_args_type = "otp: OtpParameters, nowMs: number",
        ts_return_type = "TotpCode | null"
    )]
    pub fn totp_code(&self, otp: Value, now_ms: f64) -> Result<Value> {
        let otp: RustOtpParameters =
            serde_json::from_value(otp).map_err(|_| Error::from_reason("TOTP 参数格式无效"))?;
        js_value(
            self.inner
                .totp_code(&otp, now_ms)
                .map_err(Error::from_reason)?,
        )
    }
}

#[napi]
pub struct Alert {
    inner: RustAlert,
}

#[napi]
impl Alert {
    #[napi(ts_args_type = "changed: (snapshot: AlertStatusChanged) => void")]
    pub fn watch_status(&self, changed: Function<'_, Value, ()>) -> Result<StatusSubscription> {
        subscribe::<AlertStatusChanged>(changed, |changed| self.inner.watch_status(changed))
    }
}

#[napi]
pub struct Slack {
    inner: RustSlack,
}

#[napi]
impl Slack {
    #[napi(ts_args_type = "changed: (snapshot: SlackStatusChanged) => void")]
    pub fn watch_status(&self, changed: Function<'_, Value, ()>) -> Result<StatusSubscription> {
        subscribe::<SlackStatusChanged>(changed, |changed| self.inner.watch_status(changed))
    }

    #[napi(
        ts_args_type = "endpointId: string, conversationId: string, throughTs: string, onSuccess: () => void, onError: (error: ResponsError) => void"
    )]
    pub fn mark_read(
        &self,
        endpoint_id: String,
        conversation_id: String,
        through_ts: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let slack = self.inner.clone();
        forward_request(
            async move {
                slack
                    .mark_read(&endpoint_id, &conversation_id, &through_ts)
                    .await
            },
            on_success,
            on_error,
        )
    }
}

#[napi]
pub struct Xbloom {
    inner: Arc<RustXbloom>,
}

fn xbloom_result<T: Serialize>(result: XbloomResult<T>) -> Result<Value> {
    #[derive(Serialize)]
    struct Success<T> {
        kind: &'static str,
        data: T,
    }

    match result {
        Ok(data) => js_value(Success { kind: "ok", data }),
        Err(error) => js_value(error),
    }
}

#[napi]
impl Xbloom {
    #[napi(ts_return_type = "Promise<XbloomResult<RecipeSummary[] | null>>")]
    pub async fn search(&self, query: String) -> Result<Value> {
        xbloom_result(self.inner.search(&query).await)
    }

    #[napi(ts_return_type = "Promise<XbloomResult<XbloomRecipe | null>>")]
    pub async fn recipe(&self, id: String) -> Result<Value> {
        xbloom_result(self.inner.recipe(&id).await)
    }

    #[napi(ts_return_type = "Promise<XbloomResult<XbloomSyncSummary>>")]
    pub async fn sync(&self) -> Result<Value> {
        xbloom_result(self.inner.sync().await)
    }

    #[napi(
        ts_args_type = "input: NewBrewLog",
        ts_return_type = "Promise<XbloomResult<BrewLog>>"
    )]
    pub async fn add_brew_log(&self, input: Value) -> Result<Value> {
        let input: NewBrewLog = match serde_json::from_value(input) {
            Ok(input) => input,
            Err(_) => return js_value(XbloomError::invalid_input("冲煮记录格式无效")),
        };
        xbloom_result(self.inner.add_brew_log(input).await)
    }

    #[napi(ts_return_type = "Promise<XbloomResult<BrewLog[]>>")]
    pub async fn brew_logs(&self, limit: f64) -> Result<Value> {
        if !limit.is_finite()
            || limit.fract() != 0.0
            || limit < 0.0
            || limit > 9_007_199_254_740_991.0
        {
            return js_value(XbloomError::invalid_input("日志数量须为非负整数"));
        }
        xbloom_result(self.inner.brew_logs(limit as usize).await)
    }

    #[napi(ts_return_type = "Promise<XbloomResult<BrewLog>>")]
    pub async fn add_brew_note(&self, log_id: String, text: String) -> Result<Value> {
        xbloom_result(self.inner.add_brew_note(&log_id, &text).await)
    }
}

#[napi]
pub struct AgentShell {
    inner: Arc<RustAgentShell>,
    attachments: Arc<AttachmentCache>,
    conversations: Arc<ConversationSubscriptions>,
}

#[napi]
impl AgentShell {
    #[napi(ts_return_type = "Promise<AgentShellAgent[]>")]
    pub async fn list_agents(&self, endpoint_id: String) -> Result<Value> {
        let agents = self
            .inner
            .list_agents(&endpoint_id)
            .await
            .map_err(|error| Error::from_reason(error.to_string()))?;
        js_value(agents)
    }

    #[napi(
        ts_args_type = "endpointId: string, onSuccess: (projects: AgentShellProject[]) => void, onError: (error: ResponsError) => void"
    )]
    pub fn list_projects(
        &self,
        endpoint_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move { shell.list_projects(&endpoint_id).await },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, projectId: string, agentId: string, resumeSessionId: string | null, onSuccess: (sessionId: string) => void, onError: (error: ResponsError) => void"
    )]
    pub fn create_session(
        &self,
        endpoint_id: String,
        project_id: String,
        agent_id: String,
        resume_session_id: Option<String>,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move {
                shell
                    .create_session(
                        &endpoint_id,
                        &project_id,
                        &agent_id,
                        resume_session_id.as_deref(),
                    )
                    .await
            },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, projectId: string, agentId: string, onSuccess: (sessions: AgentShellHistorySession[]) => void, onError: (error: ResponsError) => void"
    )]
    pub fn list_history(
        &self,
        endpoint_id: String,
        project_id: String,
        agent_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move {
                shell
                    .list_history(&endpoint_id, &project_id, &agent_id)
                    .await
            },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, sessionId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void"
    )]
    pub fn session_metadata(
        &self,
        endpoint_id: String,
        session_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move { shell.session_metadata(&endpoint_id, &session_id).await },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, sessionId: string, modelId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void"
    )]
    pub fn set_session_model(
        &self,
        endpoint_id: String,
        session_id: String,
        model_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move {
                shell
                    .set_session_model(&endpoint_id, &session_id, &model_id)
                    .await
            },
            on_success,
            on_error,
        )
    }

    #[napi(
        ts_args_type = "endpointId: string, sessionId: string, modeId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void"
    )]
    pub fn set_session_mode(
        &self,
        endpoint_id: String,
        session_id: String,
        mode_id: String,
        on_success: Function<'_, Value, ()>,
        on_error: Function<'_, Value, ()>,
    ) -> Result<()> {
        let shell = self.inner.clone();
        forward_request(
            async move {
                shell
                    .set_session_mode(&endpoint_id, &session_id, &mode_id)
                    .await
            },
            on_success,
            on_error,
        )
    }

    #[napi(ts_args_type = "changed: (sessions: AgentShellSession[] | null) => void")]
    pub fn watch_status(&self, changed: Function<'_, Value, ()>) -> Result<StatusSubscription> {
        subscribe::<Option<Vec<AgentShellSession>>>(changed, |changed| {
            self.inner.watch_status(changed)
        })
    }

    #[napi(
        ts_args_type = "sessionId: string, changed: (change: AgentShellConversationChange) => void, range?: 'last' | 'current'"
    )]
    pub fn register_conversation(
        &self,
        env: Env,
        session_id: String,
        changed: Function<'_, Value, ()>,
        range: Option<String>,
    ) -> Result<ConversationSubscription> {
        let changed = changed
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        let range = ConversationRange::parse(range.as_deref());
        let observer = range.and_then(|range| {
            self.conversations
                .observe_with_range(session_id, range, move |view| {
                    js_value(view).is_ok_and(|value| changed.call(value, NonBlocking) == Status::Ok)
                })
        });
        Ok(ConversationSubscription {
            inner: typed_result(env, observer)?,
        })
    }

    #[napi(ts_return_type = "Promise<ResponsError | null>")]
    pub async fn send_message(&self, session_id: String, text: String) -> Result<Value> {
        js_value(self.inner.send_message(&session_id, text).await.err())
    }

    #[napi]
    pub async fn send_draft(
        &self,
        cache_dir: String,
        endpoint_id: String,
        session_id: String,
        text: String,
        files: Vec<DraftUploadFile>,
    ) -> Result<()> {
        self.attachments
            .send_draft(
                &self.inner,
                cache_dir.into(),
                endpoint_id,
                session_id,
                text,
                files,
            )
            .await
            .map_err(Error::from_reason)
    }

    #[napi(ts_return_type = "Promise<ResponsError | null>")]
    pub async fn respond_permission(
        &self,
        session_id: String,
        permission_id: String,
        option_id: String,
    ) -> Result<Value> {
        js_value(
            self.inner
                .respond_permission(&session_id, &permission_id, &option_id)
                .await
                .err(),
        )
    }

    #[napi(
        ts_args_type = "sessionId: string, formId: string, action: 'accept' | 'decline' | 'cancel', values: Record<string, string | number | boolean | string[]>",
        ts_return_type = "Promise<ResponsError | null>"
    )]
    pub async fn respond_form(
        &self,
        session_id: String,
        form_id: String,
        action: String,
        values: Value,
    ) -> Result<Value> {
        js_value(
            self.inner
                .respond_form(&session_id, &form_id, &action, values)
                .await
                .err(),
        )
    }

    #[napi(ts_return_type = "Promise<ResponsError | null>")]
    pub async fn restart_session(&self, session_id: String) -> Result<Value> {
        js_value(self.inner.restart_session(&session_id).await.err())
    }

    #[napi(ts_return_type = "Promise<ResponsError | null>")]
    pub async fn clear_buffer(&self, session_id: String) -> Result<Value> {
        js_value(self.inner.clear_buffer(&session_id).await.err())
    }

    #[napi(ts_return_type = "Promise<ResponsError | null>")]
    pub async fn close_session(&self, session_id: String) -> Result<Value> {
        js_value(self.inner.close_session(&session_id).await.err())
    }

    #[napi]
    pub async fn cache_attachment(
        &self,
        cache_dir: String,
        session_id: String,
        source: String,
    ) -> Result<CachedAttachment> {
        self.attachments
            .clone()
            .read(&self.inner, cache_dir.into(), session_id, source)
            .await
            .map_err(Error::from_reason)
    }
    #[napi]
    pub async fn clear_session_attachments(
        &self,
        cache_dir: String,
        endpoint_id: String,
        session_id: String,
    ) {
        self.attachments
            .close(std::path::Path::new(&cache_dir), &endpoint_id, &session_id);
    }
}

#[napi]
pub struct ConversationSubscription {
    inner: ConversationObserver,
}

#[napi]
impl ConversationSubscription {
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

#[napi]
pub struct StatusSubscription {
    inner: RustStatusSubscription,
}

#[napi]
impl StatusSubscription {
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

fn subscribe<T: Serialize + 'static>(
    changed: Function<'_, Value, ()>,
    listen: impl FnOnce(Box<dyn FnMut(T) -> bool + Send>) -> RustStatusSubscription,
) -> Result<StatusSubscription> {
    let changed = changed
        .build_threadsafe_function()
        .callee_handled::<false>()
        .weak::<true>()
        .build()?;
    Ok(StatusSubscription {
        inner: listen(Box::new(move |update| {
            js_value(update).is_ok_and(|value| changed.call(value, NonBlocking) == Status::Ok)
        })),
    })
}

#[napi]
pub struct GpgDecryptor {
    inner: crate::doc::GpgDecryptor,
}

#[napi(ts_args_type = "decrypt: (ciphertextFd: number, plaintextFd: number) => Promise<void>")]
pub fn register_gpg_decryptor(
    decrypt: Function<'_, FnArgs<(i32, i32)>, Promise<()>>,
) -> Result<GpgDecryptor> {
    let decrypt = Arc::new(
        decrypt
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?,
    );
    Ok(GpgDecryptor {
        inner: crate::doc::GpgDecryptor::new(move |ciphertext, plaintext| {
            let decrypt = decrypt.clone();
            async move {
                let result = decrypt
                    .call_async(FnArgs::from((ciphertext, plaintext)))
                    .await
                    .map_err(|error| error.reason.clone())?;
                result.await.map_err(|error| error.reason.clone())
            }
        }),
    })
}

#[napi]
pub struct Reader {
    inner: crate::reader::Reader,
}

#[napi]
impl Reader {
    #[napi(ts_return_type = "Promise<ReaderBook[]>")]
    pub async fn list(&self, query: String) -> Result<Value> {
        js_value(self.inner.list(query).await.map_err(Error::from_reason)?)
    }

    #[napi]
    pub async fn cached_books(&self) -> Result<Vec<String>> {
        self.inner.cached_books().await.map_err(Error::from_reason)
    }

    #[napi(
        ts_args_type = "id: string, decryptor: GpgDecryptor, onProgress: (progress: DownloadProgress) => void",
        ts_return_type = "Promise<ReaderContent>"
    )]
    pub fn open<'env>(
        &self,
        env: &'env Env,
        id: String,
        decryptor: &GpgDecryptor,
        on_progress: Function<'_, Value, ()>,
    ) -> Result<PromiseRaw<'env, Value>> {
        let progress = forward_download_progress(on_progress)?;
        let reader = self.inner.clone();
        let decryptor = decryptor.inner.clone();
        env.spawn_future(async move {
            let content = reader
                .open(id, &decryptor, progress)
                .await
                .map_err(Error::from_reason)?;
            js_value(content.as_ref())
        })
    }

    #[napi]
    pub fn close(&self) {
        self.inner.close();
    }

    #[napi]
    pub fn position(&self, id: String, chapter: u32, offset: u32) {
        self.inner.position(id, chapter, offset);
    }

    #[napi(ts_return_type = "Promise<ReaderPreferences>")]
    pub async fn preferences(&self) -> Result<Value> {
        js_value(self.inner.preferences().await.map_err(Error::from_reason)?)
    }

    #[napi]
    pub fn set_preferences(&self, font_size: f64, theme: u32) {
        self.inner.set_preferences(font_size, theme);
    }

    #[napi(ts_return_type = "Promise<ReaderSyncResult>")]
    pub async fn sync(&self) -> Result<Value> {
        js_value(self.inner.sync().await.map_err(Error::from_reason)?)
    }
}
