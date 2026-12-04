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

/// 设备来源标识：协议稳定身份的 SHA-256 摘要，入库不保存身份明文。
pub(super) fn device_source_id(stable_id: &str) -> String {
    format!(
        "ble_device:{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(stable_id.as_bytes()))
    )
}

/// 已登记的测量设备。
#[derive(Clone, Debug)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DeviceRecord {
    /// 协议定义的设备稳定身份，档案合并与读数归属都以此为准，框架不解释其内容。
    pub stable_id: String,
    /// 最近一次见到的蓝牙地址，仅用于连接；地址会轮换的设备以其协议身份为准。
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
    migrate_stable_id(connection)?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS health_device (
                 stable_id     TEXT NOT NULL PRIMARY KEY,
                 device_id     TEXT NOT NULL,
                 device_type   TEXT NOT NULL,
                 name          TEXT NOT NULL,
                 bound_at_ms   INTEGER NOT NULL,
                 last_sync_ms  INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

/// 旧档案以蓝牙地址为主键，重建为以协议稳定身份为主键。
///
/// 存量行的身份由所属协议从广播名回填；协议已不在注册表时退回原地址。
fn migrate_stable_id(connection: &Connection) -> HealthResult<()> {
    let has_table = connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='health_device'")
        .map_err(|_| STORAGE_ERROR)?
        .exists([])
        .map_err(|_| STORAGE_ERROR)?;
    if !has_table {
        return Ok(());
    }
    let migrated = connection
        .prepare("SELECT 1 FROM pragma_table_info('health_device') WHERE name='stable_id'")
        .map_err(|_| STORAGE_ERROR)?
        .exists([])
        .map_err(|_| STORAGE_ERROR)?;
    if migrated {
        return Ok(());
    }
    let rows: Vec<(String, String, String, i64, i64)> = {
        let mut statement = connection
            .prepare(
                "SELECT device_id, device_type, name, bound_at_ms, last_sync_ms
                 FROM health_device ORDER BY bound_at_ms",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        rows
    };
    connection
        .execute_batch(
            "CREATE TABLE health_device_next (
                 stable_id     TEXT NOT NULL PRIMARY KEY,
                 device_id     TEXT NOT NULL,
                 device_type   TEXT NOT NULL,
                 name          TEXT NOT NULL,
                 bound_at_ms   INTEGER NOT NULL,
                 last_sync_ms  INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|_| STORAGE_ERROR)?;
    for (device_id, device_type, name, bound_at_ms, last_sync_ms) in rows {
        let stable_id = DeviceType::from_str(&device_type)
            .and_then(lookup)
            .map(|protocol| protocol.stable_id(&device_id, Some(&name), &[]))
            .unwrap_or_else(|| device_id.clone());
        // 同一身份回填出多行时保留最早绑定的一行
        connection
            .execute(
                "INSERT OR IGNORE INTO health_device_next
                 (stable_id, device_id, device_type, name, bound_at_ms, last_sync_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    stable_id,
                    device_id,
                    device_type,
                    name,
                    bound_at_ms,
                    last_sync_ms
                ],
            )
            .map_err(|_| STORAGE_ERROR)?;
    }
    connection
        .execute_batch(
            "DROP TABLE health_device;
             ALTER TABLE health_device_next RENAME TO health_device;",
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
        stable_id: row.get(0)?,
        device_id: row.get(1)?,
        device_type: row.get(2)?,
        name: row.get(3)?,
        bound_at_ms: row.get(4)?,
        last_sync_ms: row.get(5)?,
    })
}

const DEVICE_COLUMNS: &str = "stable_id, device_id, device_type, name, bound_at_ms, last_sync_ms";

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
        // 按协议稳定身份计算，蓝牙地址轮换不改变读数归属
        let source_id = device_source_id(&self.device.stable_id);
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
        self.health.mark_device_synced(&self.device.stable_id)?;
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
    ///
    /// 调用前须先登记（`bind_device`）当次连接使用的蓝牙地址。
    pub fn start_device_session(&self, device_id: &str) -> HealthResult<DeviceSession> {
        let connection = self.open()?;
        let device = connection
            .query_row(
                &format!("SELECT {DEVICE_COLUMNS} FROM health_device WHERE device_id = ?1"),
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

    /// 登记测量设备。身份由所属协议定义，同一设备换地址重复登记时更新地址与
    /// 名称，保留首次登记时间。
    pub fn bind_device(&self, registration: DeviceRegistration) -> HealthResult<DeviceRecord> {
        if registration.device_id.trim().is_empty() || registration.device_id.len() > 128 {
            return Err("无法识别测量设备".into());
        }
        let device_type = DeviceType::from_str(&registration.device_type)
            .ok_or_else(|| format!("不支持的设备类型：{}", registration.device_type))?;
        let name = registration.name.trim();
        if name.is_empty() || name.len() > 128 {
            return Err("设备名称无效".into());
        }
        let protocol = lookup(device_type)
            .ok_or_else(|| format!("设备类型 {} 尚无可用协议实现", registration.device_type))?;
        let stable_id = protocol.stable_id(&registration.device_id, Some(name), &[]);
        let now = now_ms();
        let connection = self.open()?;
        // bound_at_ms 沿用首次登记时间，重连同一设备不算新绑定
        connection
            .execute(
                "INSERT INTO health_device
                 (stable_id, device_id, device_type, name, bound_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (stable_id) DO UPDATE SET
                     device_id = excluded.device_id,
                     device_type = excluded.device_type,
                     name = excluded.name",
                params![
                    stable_id,
                    registration.device_id,
                    registration.device_type,
                    name,
                    now
                ],
            )
            .map_err(|_| STORAGE_ERROR)?;
        connection
            .query_row(
                &format!("SELECT {DEVICE_COLUMNS} FROM health_device WHERE stable_id = ?1"),
                params![stable_id],
                read_record,
            )
            .map_err(|_| STORAGE_ERROR.to_owned())
    }

    /// 已登记设备列表，按登记时间倒序。
    pub fn devices(&self) -> HealthResult<Vec<DeviceRecord>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {DEVICE_COLUMNS}
                 FROM health_device ORDER BY bound_at_ms DESC, stable_id"
            ))
            .map_err(|_| STORAGE_ERROR)?;
        let records = statement
            .query_map([], read_record)
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        Ok(records)
    }

    /// 记录一次成功同步的时刻。
    pub fn mark_device_synced(&self, stable_id: &str) -> HealthResult<()> {
        let connection = self.open()?;
        connection
            .execute(
                "UPDATE health_device SET last_sync_ms = ?2 WHERE stable_id = ?1",
                params![stable_id, now_ms()],
            )
            .map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("loki-health-device-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn health(&self) -> Health {
            Health::new(self.0.join("health-cache.db"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn registration(device_id: &str) -> DeviceRegistration {
        DeviceRegistration {
            device_id: device_id.to_owned(),
            device_type: "sinocare_sn".to_owned(),
            name: "SN-6XP5MS01565".to_owned(),
        }
    }

    #[test]
    fn 地址轮换后重复绑定保持单条档案() {
        let fixture = Fixture::new();
        let health = fixture.health();
        let first = health
            .bind_device(registration("46:E6:B4:CC:20:D5"))
            .unwrap();
        assert_eq!(first.stable_id, "SN-6XP5MS01565");

        // 设备换了随机地址，身份不变：更新地址、保留首次绑定时间
        let second = health
            .bind_device(registration("52:11:22:33:44:55"))
            .unwrap();
        assert_eq!(second.stable_id, "SN-6XP5MS01565");
        assert_eq!(second.device_id, "52:11:22:33:44:55");
        assert_eq!(second.bound_at_ms, first.bound_at_ms);

        let devices = health.devices().unwrap();
        assert_eq!(devices.len(), 1);
        // 会话按当前地址建立，旧地址已不在档案中
        let session = health.start_device_session("52:11:22:33:44:55").unwrap();
        assert_eq!(session.device().stable_id, "SN-6XP5MS01565");
        assert!(health.start_device_session("46:E6:B4:CC:20:D5").is_err());
    }

    #[test]
    fn 查询将设备来源摘要还原为稳定身份() {
        let fixture = Fixture::new();
        let health = fixture.health();
        health
            .bind_device(registration("46:E6:B4:CC:20:D5"))
            .unwrap();
        health
            .write_records(&[RecordEntry {
                key: RecordKey {
                    source_id: device_source_id("SN-6XP5MS01565"),
                    stream_key: "uric_acid".to_owned(),
                    source_record_key: "1-1".to_owned(),
                },
                source_kind: SourceKind::BleDevice,
                source_name: "SN-6XP5MS01565".to_owned(),
                metric: super::super::Metric::UricAcid,
                record_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
                measured_at_ms: None,
                received_at_ms: 0,
                value_scaled: 278,
                original_value: "278".to_owned(),
                original_unit: "µmol/L".to_owned(),
                measurement_key: None,
            }])
            .unwrap();
        let records = health
            .query(super::super::RecordQuery {
                metric: Some(super::super::Metric::UricAcid),
                from: None,
                to: None,
                per_metric_limit: None,
            })
            .unwrap();
        assert_eq!(records.len(), 1);
        // id 代表实例，type 供页面映射图标与显示名；摘要本身不交给界面
        assert_eq!(records[0].source.id, "SN-6XP5MS01565");
        assert_eq!(
            records[0].source.device_type.as_deref(),
            Some("sinocare_sn")
        );
    }

    #[test]
    fn 旧地址档案迁移为协议身份() {
        let fixture = Fixture::new();
        let path = fixture.0.join("health-cache.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE health_device (
                         device_id     TEXT NOT NULL PRIMARY KEY,
                         device_type   TEXT NOT NULL,
                         name          TEXT NOT NULL,
                         bound_at_ms   INTEGER NOT NULL,
                         last_sync_ms  INTEGER NOT NULL DEFAULT 0
                     );
                     INSERT INTO health_device
                     (device_id, device_type, name, bound_at_ms, last_sync_ms)
                     VALUES ('46:E6:B4:CC:20:D5', 'sinocare_sn', 'SN-6XP5MS01565', 123, 0);",
                )
                .unwrap();
        }
        let health = Health::new(path);
        let devices = health.devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].stable_id, "SN-6XP5MS01565");
        assert_eq!(devices[0].device_id, "46:E6:B4:CC:20:D5");
        assert_eq!(devices[0].bound_at_ms, 123);

        // 迁移后按身份合并：新地址绑定不再产生第二条档案
        health
            .bind_device(registration("52:11:22:33:44:55"))
            .unwrap();
        let devices = health.devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "52:11:22:33:44:55");
        assert_eq!(devices[0].bound_at_ms, 123);
    }
}
