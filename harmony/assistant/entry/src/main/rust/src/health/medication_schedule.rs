use std::collections::BTreeSet;

use chrono::NaiveTime;
use http::{Method, header};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use super::{Health, HealthResult, STORAGE_ERROR};
use crate::{
    network::{HeaderField, ResponsError, ServiceRequest, ServiceState},
    service_proxy::ServiceProxy,
};

pub(super) const LOCAL_PLAN: &str = "";
const MEDICATION_PLANS_PATH: &str = "/health/medication-plans";
const WEEKDAYS: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct ScheduledMedication {
    pub name: String,
    pub time: String,
    #[serde(default)]
    pub weekdays: Vec<String>,
    pub quantity: f64,
    pub unit: String,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct ConfigField {
    pub key: String,
    pub label: String,
    pub kind: String,
    pub choices: Vec<String>,
    pub value: String,
    pub selected: Vec<String>,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationConfigRecord {
    pub name: String,
    pub fields: Vec<ConfigField>,
}

impl ScheduledMedication {
    fn validate(&mut self) -> HealthResult<()> {
        self.name = self.name.trim().into();
        self.unit = self.unit.trim().into();
        let time = NaiveTime::parse_from_str(self.time.trim(), "%H:%M")
            .map_err(|_| "请输入有效的服药时间（HH:mm）")?;
        self.time = time.format("%H:%M").to_string();
        if self.name.is_empty()
            || self.name.chars().count() > 80
            || self.name.chars().any(char::is_control)
        {
            return Err("请输入药品名称（最多 80 字，不含控制字符）".into());
        }
        if !self.quantity.is_finite()
            || self.quantity <= 0.0
            || self.unit.is_empty()
            || self.unit.chars().count() > 12
        {
            return Err("请输入大于 0 的数量和有效单位".into());
        }
        if self
            .weekdays
            .iter()
            .any(|day| !WEEKDAYS.contains(&day.as_str()))
        {
            return Err("服药日无效".into());
        }
        self.weekdays
            .sort_by_key(|day| WEEKDAYS.iter().position(|value| *value == day));
        self.weekdays.dedup();
        Ok(())
    }
}

pub(super) fn scheduled_on(plan: &ScheduledMedication, day: chrono::Weekday) -> bool {
    plan.weekdays.is_empty()
        || plan
            .weekdays
            .iter()
            .any(|value| value == WEEKDAYS[day.num_days_from_monday() as usize])
}

fn canonical(plans: &mut [ScheduledMedication]) -> HealthResult<()> {
    let mut doses = BTreeSet::new();
    for plan in &mut *plans {
        plan.validate()?;
        for day in WEEKDAYS {
            if (plan.weekdays.is_empty() || plan.weekdays.iter().any(|value| value == day))
                && !doses.insert((plan.name.as_str(), plan.time.as_str(), day))
            {
                return Err(format!("{}在{} {}已有服药安排", plan.name, day, plan.time));
            }
        }
    }
    plans.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then(a.time.cmp(&b.time))
            .then(a.weekdays.cmp(&b.weekdays))
    });
    Ok(())
}

pub(super) fn ensure_tables(connection: &Connection) -> HealthResult<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS medication_schedule (
             singleton INTEGER PRIMARY KEY CHECK (singleton = 1), plans TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS sync_state.medication_schedule_base (
             endpoint TEXT PRIMARY KEY, plans TEXT NOT NULL
         );",
        )
        .map_err(|_| STORAGE_ERROR.into())
}

fn decode(value: &str) -> HealthResult<Vec<ScheduledMedication>> {
    serde_json::from_str(value).map_err(|_| STORAGE_ERROR.into())
}

fn encode(value: &[ScheduledMedication]) -> HealthResult<String> {
    serde_json::to_string(value).map_err(|_| STORAGE_ERROR.into())
}

pub(super) fn read_schedule(connection: &Connection) -> HealthResult<Vec<ScheduledMedication>> {
    let value: Option<String> = connection
        .query_row(
            "SELECT plans FROM medication_schedule WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| STORAGE_ERROR)?;
    if let Some(value) = value {
        return decode(&value);
    }

    // 首次打开旧数据库时按药品名迁移；同名计划优先取最近绑定的药盒。
    let mut statement = connection
        .prepare(
            "SELECT p.name, p.time, p.quantity, p.unit FROM health_medication_plan p
          LEFT JOIN health_device d ON d.stable_id = p.device
          ORDER BY d.bound_at_ms DESC, p.device, p.compartment",
        )
        .map_err(|_| STORAGE_ERROR)?;
    let rows = statement
        .query_map([], |row| {
            Ok(ScheduledMedication {
                name: row.get(0)?,
                time: row.get(1)?,
                weekdays: vec![],
                quantity: row.get(2)?,
                unit: row.get(3)?,
            })
        })
        .map_err(|_| STORAGE_ERROR)?;
    let mut plans = std::collections::BTreeMap::new();
    for row in rows {
        let plan = row.map_err(|_| STORAGE_ERROR)?;
        plans.entry(plan.name.clone()).or_insert(plan);
    }
    let plans: Vec<_> = plans.into_values().collect();
    connection
        .execute(
            "INSERT OR IGNORE INTO medication_schedule (singleton, plans) VALUES (1, ?1)",
            [encode(&plans)?],
        )
        .map_err(|_| STORAGE_ERROR)?;
    let saved: String = connection
        .query_row(
            "SELECT plans FROM medication_schedule WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| STORAGE_ERROR)?;
    decode(&saved)
}

fn write_schedule(connection: &Connection, plans: &[ScheduledMedication]) -> HealthResult<()> {
    connection
        .execute(
            "UPDATE medication_schedule SET plans = ?1 WHERE singleton = 1",
            [encode(plans)?],
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

#[derive(Deserialize)]
struct EditorMetadata {
    structure: EditorStructure,
    #[serde(flatten)]
    types: std::collections::BTreeMap<String, EditorType>,
}

#[derive(Deserialize)]
struct EditorStructure {
    fields: Vec<EditorField>,
}

#[derive(Deserialize)]
struct EditorField {
    key: String,
    label: String,
    data_type: String,
    list: Option<EditorList>,
}

#[derive(Deserialize)]
struct EditorList {
    item_type: EditorReference,
}

#[derive(Deserialize)]
struct EditorReference {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct EditorType {
    #[serde(rename = "enum")]
    choices: Vec<String>,
}

fn editor_metadata() -> &'static EditorMetadata {
    static META: std::sync::OnceLock<EditorMetadata> = std::sync::OnceLock::new();
    META.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../../../../../library/service-proxy/src/medication-plan-meta.json"
        ))
        .expect("服药计划共享元数据须有效")
    })
}

fn config_record(plan: Option<ScheduledMedication>) -> MedicationConfigRecord {
    let meta = editor_metadata();
    let name = plan
        .as_ref()
        .map(|plan| plan.name.clone())
        .unwrap_or_default();
    let value = serde_json::to_value(plan).expect("服药计划可编码");
    let fields = meta
        .structure
        .fields
        .iter()
        .map(|field| {
            let current = &value[&field.key];
            let choices = field
                .list
                .as_ref()
                .and_then(|list| list.item_type.name.rsplit_once('.'))
                .and_then(|(_, name)| meta.types.get(name))
                .map(|item| item.choices.clone())
                .unwrap_or_default();
            let selected = current
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            let value = match current {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => {
                    number.as_f64().map(|n| n.to_string()).unwrap_or_default()
                }
                _ => String::new(),
            };
            ConfigField {
                key: field.key.clone(),
                label: field.label.clone(),
                kind: field.data_type.clone(),
                choices,
                selected,
                value,
            }
        })
        .collect();
    MedicationConfigRecord { name, fields }
}

fn configuration_plan(record: &MedicationConfigRecord) -> HealthResult<ScheduledMedication> {
    let lookup = |key| {
        record
            .fields
            .iter()
            .find(|field| field.key == key)
            .ok_or("服药计划字段不完整")
    };
    Ok(ScheduledMedication {
        name: record.name.clone(),
        time: lookup("time")?.value.clone(),
        weekdays: lookup("weekdays")?.selected.clone(),
        quantity: lookup("quantity")?
            .value
            .trim()
            .parse()
            .map_err(|_| "请输入有效的每次数量")?,
        unit: lookup("unit")?.value.clone(),
    })
}

#[derive(Deserialize, Serialize)]
struct MedicationPlans {
    plans: Vec<ScheduledMedication>,
}

async fn fetch_medication_plans(
    target: &ServiceState,
    proxy: &ServiceProxy,
) -> HealthResult<(Vec<ScheduledMedication>, String)> {
    let response = proxy
        .request::<MedicationPlans>(
            target.generation,
            ServiceRequest::get(MEDICATION_PLANS_PATH),
        )
        .await
        .map_err(|error| error.to_string())?;
    let etag = response
        .headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(header::ETAG.as_str()))
        .map(|field| field.value.trim())
        .filter(|tag| {
            tag.strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .is_some_and(|digest| {
                    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
        .ok_or("电脑返回了无效的服药计划版本")?;
    let mut plans = response.data.plans;
    canonical(&mut plans)?;
    Ok((plans, etag.to_owned()))
}

impl Health {
    pub fn scheduled_medications(&self) -> HealthResult<Vec<ScheduledMedication>> {
        let mut plans = read_schedule(&self.open()?)?;
        plans.sort_by(|a, b| a.time.cmp(&b.time).then(a.name.cmp(&b.name)));
        Ok(plans)
    }

    pub fn medication_configuration(&self) -> HealthResult<Vec<MedicationConfigRecord>> {
        Ok(read_schedule(&self.open()?)?
            .into_iter()
            .map(|plan| config_record(Some(plan)))
            .collect())
    }

    pub fn new_medication_configuration(&self) -> MedicationConfigRecord {
        config_record(None)
    }

    pub fn save_medication_configuration(
        &self,
        original: &[MedicationConfigRecord],
        records: &[MedicationConfigRecord],
    ) -> HealthResult<()> {
        let previous = original
            .iter()
            .map(configuration_plan)
            .collect::<HealthResult<Vec<_>>>()?;
        let mut plans = records
            .iter()
            .map(configuration_plan)
            .collect::<HealthResult<Vec<_>>>()?;
        canonical(&mut plans)?;
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        if read_schedule(&tx)? != previous {
            return Err("计划已变化，请重新打开后编辑".into());
        }
        write_schedule(&tx, &plans)?;
        tx.commit().map_err(|_| STORAGE_ERROR.into())
    }

    pub(super) async fn sync_medication_schedule(
        &self,
        target: &ServiceState,
        proxy: &ServiceProxy,
    ) -> HealthResult<u32> {
        let store = self.clone();
        let endpoint = target.endpoint_id.clone();
        let (local, base) = spawn_blocking(move || {
            let connection = store.open()?;
            let local = read_schedule(&connection)?;
            let base: Option<String> = connection
                .query_row(
                    "SELECT plans FROM sync_state.medication_schedule_base WHERE endpoint = ?1",
                    [&endpoint],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|_| STORAGE_ERROR)?;
            Ok::<_, String>((local, base.as_deref().map(decode).transpose()?))
        })
        .await
        .map_err(|_| STORAGE_ERROR)??;
        let (mut remote, etag) = fetch_medication_plans(target, proxy).await?;
        let mut requests = 1;
        let base = base.as_deref().unwrap_or_default();
        if remote.as_slice() == base && local.as_slice() != base {
            let body = serde_json::to_value(MedicationPlans {
                plans: local.clone(),
            })
            .map_err(|_| "无法编码服药计划")?;
            requests += 1;
            let response = proxy
                .request::<MedicationPlans>(
                    target.generation,
                    ServiceRequest {
                        method: Method::PUT,
                        path: MEDICATION_PLANS_PATH.into(),
                        query: vec![],
                        headers: vec![HeaderField {
                            name: header::IF_MATCH.to_string(),
                            value: etag,
                        }],
                        body: Some(body),
                    },
                )
                .await;
            remote = match response {
                Ok(response) => response.data.plans,
                Err(ResponsError::Services(error)) if error.status == 412 => {
                    requests += 1;
                    fetch_medication_plans(target, proxy).await?.0
                }
                Err(error) => return Err(error.to_string()),
            };
            canonical(&mut remote)?;
        }
        let store = self.clone();
        let endpoint = target.endpoint_id.clone();
        spawn_blocking(move || store.apply_medication_sync(&endpoint, &local, &remote))
            .await
            .map_err(|_| STORAGE_ERROR)??;
        Ok(requests)
    }

    fn apply_medication_sync(
        &self,
        endpoint: &str,
        local: &[ScheduledMedication],
        remote: &[ScheduledMedication],
    ) -> HealthResult<()> {
        let mut connection = self.open()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let current = read_schedule(&tx)?;
        if current == local {
            write_schedule(&tx, remote)?;
        } else if remote != local {
            // 同步期间有新编辑。保留上一基线，以便下一轮仍能检测本次远端变更。
            return tx.commit().map_err(|_| STORAGE_ERROR.into());
        }
        tx.execute(
            "INSERT INTO sync_state.medication_schedule_base (endpoint, plans) VALUES (?1, ?2)
                 ON CONFLICT(endpoint) DO UPDATE SET plans = excluded.plans",
            params![endpoint, encode(remote)?],
        )
        .map_err(|_| STORAGE_ERROR)?;
        tx.commit().map_err(|_| STORAGE_ERROR.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(std::path::PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("loki-schedule-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn health(&self) -> Health {
            Health::new(self.0.join("health.db"))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn plan(time: &str) -> ScheduledMedication {
        ScheduledMedication {
            name: "维生素".into(),
            time: time.into(),
            weekdays: vec![],
            quantity: 1.0,
            unit: "片".into(),
        }
    }

    fn save(health: &Health, plans: Vec<ScheduledMedication>) {
        let original = health.medication_configuration().unwrap();
        let edited: Vec<_> = plans
            .into_iter()
            .map(|plan| config_record(Some(plan)))
            .collect();
        health
            .save_medication_configuration(&original, &edited)
            .unwrap();
    }

    #[test]
    fn saves_without_a_device_and_survives_opening_the_database_again() {
        let fixture = Fixture::new();
        let health = fixture.health();
        let schedule = plan("08:30");
        save(&health, vec![schedule.clone()]);
        assert!(health.devices().unwrap().is_empty());
        assert_eq!(
            fixture.health().scheduled_medications().unwrap(),
            [schedule]
        );
        assert_eq!(health.medication_day().unwrap().groups[0].time, "08:30");
        save(&health, vec![]);
        assert!(fixture.health().scheduled_medications().unwrap().is_empty());
    }

    #[test]
    fn saves_same_name_times_in_the_existing_list_and_confirms_them_independently() {
        let fixture = Fixture::new();
        let health = fixture.health();
        let morning = plan("08:30");
        let mut evening = plan("20:00");
        evening.quantity = 2.0;
        save(&health, vec![morning.clone()]);
        let stale = health.medication_configuration().unwrap();
        save(&health, vec![evening.clone(), morning.clone()]);

        let reopened = fixture.health();
        assert_eq!(
            read_schedule(&reopened.open().unwrap()).unwrap(),
            [morning.clone(), evening.clone()]
        );
        assert!(reopened.save_medication_configuration(&stale, &[]).is_err());
        let original = reopened.medication_configuration().unwrap();
        let overlap = vec![
            config_record(Some(morning.clone())),
            config_record(Some(morning)),
        ];
        assert!(
            reopened
                .save_medication_configuration(&original, &overlap)
                .is_err()
        );

        let day = reopened.medication_day().unwrap();
        assert_eq!(day.groups[0].time, "08:30");
        assert_eq!(day.groups[1].time, "20:00");
        assert_eq!(day.groups[1].items[0].plan.quantity, 2.0);
        reopened
            .confirm_medication(&day.date, &[day.groups[1].items[0].plan.clone()])
            .unwrap();
        let day = reopened.medication_day().unwrap();
        assert!(!day.groups[0].items[0].taken);
        assert!(day.groups[1].items[0].taken);

        let mut monday = evening.clone();
        monday.weekdays = vec!["周一".into()];
        evening.weekdays = vec!["周二".into()];
        save(&reopened, vec![monday.clone(), evening.clone()]);
        assert_eq!(reopened.scheduled_medications().unwrap(), [monday, evening]);
    }

    #[test]
    fn sync_retains_later_local_edits_and_checks_server_changes_again() {
        let fixture = Fixture::new();
        let health = fixture.health();
        let base = plan("08:30");
        let original = plan("09:00");
        let newer = plan("09:30");
        let remote = plan("10:00");
        save(&health, vec![base.clone()]);
        health
            .apply_medication_sync("pc", &[base.clone()], &[base.clone()])
            .unwrap();
        save(&health, vec![original.clone()]);
        save(&health, vec![newer.clone()]);
        health
            .apply_medication_sync("pc", &[original], &[remote.clone()])
            .unwrap();
        assert_eq!(health.scheduled_medications().unwrap(), [newer.clone()]);
        let connection = health.open().unwrap();
        let persisted: String = connection
            .query_row(
                "SELECT plans FROM sync_state.medication_schedule_base WHERE endpoint = 'pc'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(decode(&persisted).unwrap(), [base]);
        health
            .apply_medication_sync("pc", &[newer], &[remote.clone()])
            .unwrap();
        assert_eq!(health.scheduled_medications().unwrap(), [remote]);
    }
}
