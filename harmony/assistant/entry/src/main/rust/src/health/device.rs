//! 测量设备档案与设备类型。
//!
//! 设备类型即协议族：同类型设备共用帧格式与指令时序。本模块只服务于健康数据采集，
//! 与 iroh 网络设备体系（`library/service-proxy` 的 pairing 与 `DeviceType`）无关。
//! 按 `docs/health.org` 的约定，设备配置属于本机数据，不参与日记同步。

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Local, TimeZone};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

#[cfg(any(target_env = "ohos", test))]
use crate::actor::Actor;

use super::protocol::{DeviceTransport, Reading, Session, SessionAction, detect, lookup};
use super::{Health, HealthResult, RecordEntry, RecordKey, STORAGE_ERROR, SourceKind};

/// 测量设备类型，取值即协议标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceType {
    /// 三诺 SN 协议（帧头 `53 4E`），EA-19 血糖尿酸仪等型号共用。
    SinocareSn,
}

impl DeviceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeviceType::SinocareSn => "sinocare_sn",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "sinocare_sn" => Some(DeviceType::SinocareSn),
            _ => None,
        }
    }
}

/// 依据广播名识别设备类型键，未匹配到已注册协议时返回 `None`。
pub fn detect_device_type(advertised_name: &str) -> Option<&'static str> {
    detect(advertised_name).map(|protocol| protocol.device_type().as_str())
}

/// 按设备类型键取 BLE 传输参数，类型未注册时返回 `None`。
pub fn device_transport(device_type: &str) -> Option<DeviceTransport> {
    DeviceType::from_str(device_type)
        .and_then(lookup)
        .map(|protocol| protocol.transport())
}

/// 已登记的测量设备。
#[derive(Clone, Debug)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DeviceRecord {
    /// 蓝牙地址等设备稳定标识。
    pub device_id: String,
    /// 设备类型键，取值同 `DeviceType::as_str`。
    pub device_type: String,
    pub name: String,
    pub bound_at_ms: i64,
    /// 最近一次成功同步的时刻（UTC 毫秒），未同步过为 0。
    pub last_sync_ms: i64,
}

/// 登记设备的输入。
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DeviceRegistration {
    pub device_id: String,
    /// 设备类型键，须为 `DeviceType` 已支持的取值。
    pub device_type: String,
    pub name: String,
}

/// 设备档案表。与 `health_record` 同库，保证设备与读数在一个事务内一致。
pub(super) fn ensure_table(connection: &Connection) -> HealthResult<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS health_device (
                 device_id     TEXT NOT NULL PRIMARY KEY,
                 device_type   TEXT NOT NULL,
                 name          TEXT NOT NULL,
                 bound_at_ms   INTEGER NOT NULL,
                 last_sync_ms  INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn read_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceRecord> {
    Ok(DeviceRecord {
        device_id: row.get(0)?,
        device_type: row.get(1)?,
        name: row.get(2)?,
        bound_at_ms: row.get(3)?,
        last_sync_ms: row.get(4)?,
    })
}

/// 一次设备同步会话，持有协议时序、设备档案与已解析读数。
///
/// 生命周期覆盖一次「连接 → 拉取历史 → 入库」。传输层只负责按 [`DeviceSession::step`]
/// 收发字节，协议语义与记录归属全部在此闭合。
pub struct DeviceSession {
    health: Health,
    device: DeviceRecord,
    session: Box<dyn Session>,
    readings: Vec<Reading>,
}

impl DeviceSession {
    pub fn device(&self) -> &DeviceRecord {
        &self.device
    }

    /// 协议时序的下一步动作，由传输层执行。
    pub fn step(&mut self) -> SessionAction {
        self.session.step()
    }

    /// 喂入设备通知的原始字节，返回本次新解析出的读数。
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Reading>, String> {
        let readings = self.session.feed(bytes)?;
        self.readings.extend(readings.iter().cloned());
        Ok(readings)
    }

    /// 本次会话已解析的全部读数。
    pub fn readings(&self) -> &[Reading] {
        &self.readings
    }

    /// 将已解析读数写入本机存储并记录同步时刻，返回新增或更新的条数。
    pub fn commit(&self) -> HealthResult<u32> {
        if self.readings.is_empty() {
            return Ok(0);
        }
        let received_at_ms = now_ms();
        // 设备蓝牙地址不入库明文，仅保存摘要作为来源标识
        let source_id = format!(
            "ble_device:{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(self.device.device_id.as_bytes()))
        );
        let entries: Vec<RecordEntry> = self
            .readings
            .iter()
            .map(|reading| {
                // 设备未提供测量时刻时，按首次接收时间归档
                let measured_at_ms = reading.measured_at_ms.unwrap_or(received_at_ms);
                let measured_at = Local
                    .timestamp_millis_opt(measured_at_ms)
                    .single()
                    .unwrap_or_else(Local::now);
                RecordEntry {
                    key: RecordKey {
                        source_id: source_id.clone(),
                        // 同一次测量的多个指标按 stream_key 分流，避免相互覆盖
                        stream_key: reading.metric.as_str().to_owned(),
                        source_record_key: reading.measurement_id.clone(),
                    },
                    source_kind: SourceKind::BleDevice,
                    source_name: self.device.name.clone(),
                    metric: reading.metric,
                    record_date: measured_at.date_naive(),
                    measured_at_ms: Some(measured_at_ms),
                    received_at_ms,
                    value_scaled: reading.value_scaled,
                    original_value: reading.original_value.clone(),
                    original_unit: reading.original_unit.clone(),
                    measurement_key: Some(format!("{}:{}", source_id, reading.measurement_id)),
                }
            })
            .collect();
        let changed = self.health.write_records(&entries)?;
        self.health.mark_device_synced(&self.device.device_id)?;
        Ok(changed)
    }
}

#[cfg(any(target_env = "ohos", test))]
const SESSION_CLOSED: &str = "设备会话已失效";

#[cfg(any(target_env = "ohos", test))]
pub(crate) struct DeviceSessionHandle(Actor<DeviceSession>);

#[cfg(any(target_env = "ohos", test))]
impl DeviceSessionHandle {
    pub(crate) fn new(session: DeviceSession) -> HealthResult<Self> {
        Actor::start("loki-health-device", session)
            .map(Self)
            .map_err(|_| SESSION_CLOSED.to_owned())
    }

    pub(crate) fn device(&self) -> HealthResult<DeviceRecord> {
        self.0
            .request(|session| session.device().clone())
            .ok_or_else(|| SESSION_CLOSED.to_owned())
    }

    pub(crate) fn step(&self) -> HealthResult<SessionAction> {
        self.0
            .request(DeviceSession::step)
            .ok_or_else(|| SESSION_CLOSED.to_owned())
    }

    pub(crate) fn feed(&self, bytes: Vec<u8>) -> HealthResult<Vec<Reading>> {
        self.0
            .request(move |session| session.feed(&bytes))
            .ok_or_else(|| SESSION_CLOSED.to_owned())?
    }

    pub(crate) fn readings(&self) -> HealthResult<Vec<Reading>> {
        self.0
            .request(|session| session.readings().to_vec())
            .ok_or_else(|| SESSION_CLOSED.to_owned())
    }

    pub(crate) async fn commit(&self) -> HealthResult<u32> {
        self.0
            .request_async(|session| session.commit())
            .await
            .ok_or_else(|| SESSION_CLOSED.to_owned())?
    }
}

impl Health {
    /// 为已登记设备建立一次同步会话。设备未登记或类型无对应协议时报错。
    pub fn start_device_session(&self, device_id: &str) -> HealthResult<DeviceSession> {
        let connection = self.open()?;
        let device = connection
            .query_row(
                "SELECT device_id, device_type, name, bound_at_ms, last_sync_ms
                 FROM health_device WHERE device_id = ?1",
                params![device_id],
                read_record,
            )
            .map_err(|_| "设备尚未登记".to_owned())?;
        let device_type = DeviceType::from_str(&device.device_type)
            .ok_or_else(|| format!("不支持的设备类型：{}", device.device_type))?;
        let protocol = lookup(device_type)
            .ok_or_else(|| format!("设备类型 {} 尚无可用协议实现", device.device_type))?;
        Ok(DeviceSession {
            health: self.clone(),
            device,
            session: protocol.start_session(),
            readings: Vec::new(),
        })
    }

    /// 登记测量设备。同一设备重复登记时更新名称与设备信息，保留首次登记时间。
    pub fn bind_device(&self, registration: DeviceRegistration) -> HealthResult<DeviceRecord> {
        if registration.device_id.trim().is_empty() || registration.device_id.len() > 128 {
            return Err("无法识别测量设备".into());
        }
        if DeviceType::from_str(&registration.device_type).is_none() {
            return Err(format!("不支持的设备类型：{}", registration.device_type));
        }
        let name = registration.name.trim();
        if name.is_empty() || name.len() > 128 {
            return Err("设备名称无效".into());
        }
        let now = now_ms();
        let connection = self.open()?;
        // bound_at_ms 沿用首次登记时间，重连同一设备不算新绑定
        connection
            .execute(
                "INSERT INTO health_device
                 (device_id, device_type, name, bound_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (device_id) DO UPDATE SET
                     device_type = excluded.device_type,
                     name = excluded.name",
                params![registration.device_id, registration.device_type, name, now],
            )
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .query_row(
                "SELECT device_id, device_type, name, bound_at_ms, last_sync_ms
                 FROM health_device WHERE device_id = ?1",
                params![registration.device_id],
                read_record,
            )
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    /// 已登记设备列表，按登记时间倒序。
    pub fn devices(&self) -> HealthResult<Vec<DeviceRecord>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(
                "SELECT device_id, device_type, name, bound_at_ms, last_sync_ms
                 FROM health_device ORDER BY bound_at_ms DESC, device_id",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let records = statement
            .query_map([], read_record)
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        Ok(records)
    }

    /// 记录一次成功同步的时刻。
    pub fn mark_device_synced(&self, device_id: &str) -> HealthResult<()> {
        let connection = self.open()?;
        connection
            .execute(
                "UPDATE health_device SET last_sync_ms = ?2 WHERE device_id = ?1",
                params![device_id, now_ms()],
            )
            .map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }
}
