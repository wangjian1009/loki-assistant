use chrono::{Datelike, Local, NaiveTime};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{
    Health, HealthResult, STORAGE_ERROR,
    device::DeviceType,
    medication_schedule::{LOCAL_PLAN, read_schedule, scheduled_on},
};

#[derive(Clone)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationPlan {
    pub device: String,
    pub compartment: u32,
    pub name: String,
    pub quantity: f64,
    pub unit: String,
    pub time: String,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationItem {
    pub plan: MedicationPlan,
    pub taken: bool,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationGroup {
    pub time: String,
    pub items: Vec<MedicationItem>,
    pub pending: u32,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationDay {
    pub date: String,
    pub groups: Vec<MedicationGroup>,
}

#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct MedicationRecord {
    pub plan: MedicationPlan,
    pub date: String,
    pub taken_time: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct DiaryMedication {
    pub name: String,
    pub time: String,
    pub taken_time: String,
    pub quantity: String,
    pub unit: String,
}

pub(super) fn store_diary_medication(
    connection: &Connection,
    endpoint: &str,
    date: &str,
    row: &DiaryMedication,
) -> HealthResult<u32> {
    let quantity = row
        .quantity
        .parse::<f64>()
        .ok()
        .filter(|quantity| quantity.is_finite() && *quantity > 0.0)
        .ok_or("电脑返回了无效的服药数量")?;
    let added = connection.execute(
        "INSERT INTO health_medication (device, compartment, date, time, name, taken_time, quantity, unit)
         SELECT ?1, 0, ?2, ?3, ?4, ?5, ?6, ?7
         WHERE NOT EXISTS (SELECT 1 FROM health_medication WHERE date = ?2 AND time = ?3 AND name = ?4)",
        params![LOCAL_PLAN, date, row.time, row.name, row.taken_time, quantity, row.unit],
    ).map_err(|_| STORAGE_ERROR)?;
    connection
        .execute(
            "UPDATE health_medication SET taken_time = ?4, quantity = ?5, unit = ?6
          WHERE date = ?1 AND time = ?2 AND name = ?3
            AND (taken_time, quantity, unit) IS NOT (?4, ?5, ?6)",
            params![date, row.time, row.name, row.taken_time, quantity, row.unit],
        )
        .map_err(|_| STORAGE_ERROR)?;
    confirm_diary_medication(connection, endpoint, date, row)?;
    Ok(added as u32)
}

pub(super) fn confirm_diary_medication(
    connection: &Connection,
    endpoint: &str,
    date: &str,
    row: &DiaryMedication,
) -> HealthResult<()> {
    connection
        .execute(
            "INSERT OR IGNORE INTO sync_state.medication_receipt (endpoint, date, time, name)
         VALUES (?1, ?2, ?3, ?4)",
            params![endpoint, date, row.time, row.name],
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

pub(super) fn diary_medications(
    connection: &Connection,
    endpoint: &str,
    range: Option<&(String, String)>,
) -> HealthResult<Vec<(String, DiaryMedication, bool)>> {
    let (from, through) = range.map_or((None, None), |(from, through)| (Some(from), Some(through)));
    let mut query = connection.prepare(
        "SELECT date, time, name, taken_time, quantity, unit,
                EXISTS (SELECT 1 FROM sync_state.medication_receipt r
                         WHERE r.endpoint = ?1 AND r.date = m.date AND r.time = m.time AND r.name = m.name)
           FROM health_medication m
          WHERE (?2 IS NULL OR date >= ?2) AND (?3 IS NULL OR date <= ?3)
          ORDER BY date, time, name, taken_time DESC, device, compartment",
    ).map_err(|_| STORAGE_ERROR)?;
    let mut rows = query
        .query_map(params![endpoint, from, through], |row| {
            Ok((
                row.get::<_, String>(0)?,
                DiaryMedication {
                    time: row.get(1)?,
                    name: row.get(2)?,
                    taken_time: row.get(3)?,
                    quantity: row.get::<_, f64>(4)?.to_string(),
                    unit: row.get(5)?,
                },
                row.get(6)?,
            ))
        })
        .map_err(|_| STORAGE_ERROR)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| STORAGE_ERROR)?;
    rows.dedup_by(|a, b| a.0 == b.0 && a.1.time == b.1.time && a.1.name == b.1.name);
    Ok(rows)
}

pub(super) fn ensure_tables(connection: &Connection) -> HealthResult<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS health_medication_plan (
                 device TEXT NOT NULL, compartment INTEGER NOT NULL CHECK(compartment BETWEEN 1 AND 4),
                 name TEXT NOT NULL, quantity REAL NOT NULL CHECK(quantity > 0),
                 unit TEXT NOT NULL, time TEXT NOT NULL,
                 PRIMARY KEY (device, compartment)
             );
             CREATE TABLE IF NOT EXISTS health_medication (
                 device TEXT NOT NULL, compartment INTEGER NOT NULL,
                 name TEXT NOT NULL, quantity REAL NOT NULL, unit TEXT NOT NULL,
                 time TEXT NOT NULL, date TEXT NOT NULL, taken_time TEXT NOT NULL,
                 PRIMARY KEY (device, compartment, date, time, name)
             );",
        )
        .map_err(|_| STORAGE_ERROR)?;
    Ok(())
}

fn read_plan(row: &rusqlite::Row<'_>) -> rusqlite::Result<MedicationPlan> {
    Ok(MedicationPlan {
        device: row.get(0)?,
        compartment: row.get(1)?,
        name: row.get(2)?,
        quantity: row.get(3)?,
        unit: row.get(4)?,
        time: row.get(5)?,
    })
}

fn validate_compartment(
    connection: &Connection,
    device: &str,
    compartment: u32,
) -> HealthResult<()> {
    if !(1..=4).contains(&compartment) {
        return Err("药仓编号无效".into());
    }
    let found: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM health_device WHERE stable_id = ?1 AND device_type = ?2)",
            params![device, DeviceType::HipeePb1.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| STORAGE_ERROR)?;
    if !found {
        return Err("请先登记智能药盒".into());
    }
    Ok(())
}

impl Health {
    pub fn medication_plans(&self) -> HealthResult<Vec<MedicationPlan>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(
                "SELECT device, compartment, name, quantity, unit, time
                        FROM health_medication_plan ORDER BY device, compartment",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let rows = statement
            .query_map([], read_plan)
            .map_err(|_| STORAGE_ERROR)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR.into())
    }

    pub fn save_medication_plan(&self, plan: MedicationPlan) -> HealthResult<()> {
        let name = plan.name.trim();
        let unit = plan.unit.trim();
        let time = NaiveTime::parse_from_str(plan.time.trim(), "%H:%M")
            .map_err(|_| "请输入有效的服药时间（HH:mm）")?;
        if name.is_empty() || name.chars().count() > 80 {
            return Err("请输入药品名称（最多 80 字）".into());
        }
        if !plan.quantity.is_finite()
            || plan.quantity <= 0.0
            || unit.is_empty()
            || unit.chars().count() > 12
        {
            return Err("请输入大于 0 的数量和有效单位".into());
        }
        let connection = self.open()?;
        validate_compartment(&connection, &plan.device, plan.compartment)?;
        connection.execute(
            "INSERT INTO health_medication_plan (device, compartment, name, quantity, unit, time)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (device, compartment) DO UPDATE SET
                 name = excluded.name, quantity = excluded.quantity, unit = excluded.unit, time = excluded.time",
            params![plan.device, plan.compartment, name, plan.quantity, unit, time.format("%H:%M").to_string()],
        ).map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }

    pub fn clear_medication_plan(&self, device: &str, compartment: u32) -> HealthResult<()> {
        let connection = self.open()?;
        validate_compartment(&connection, device, compartment)?;
        connection
            .execute(
                "DELETE FROM health_medication_plan WHERE device = ?1 AND compartment = ?2",
                params![device, compartment],
            )
            .map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }

    pub fn medication_day(&self) -> HealthResult<MedicationDay> {
        let now = Local::now();
        let date = now.format("%F").to_string();
        let connection = self.open()?;
        let mut plans = read_schedule(&connection)?;
        plans.sort_by(|a, b| a.time.cmp(&b.time).then(a.name.cmp(&b.name)));
        let mut statement = connection
            .prepare("SELECT name, time FROM health_medication WHERE date = ?1")
            .map_err(|_| STORAGE_ERROR)?;
        let taken = statement
            .query_map([&date], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| STORAGE_ERROR)?
            .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
            .map_err(|_| STORAGE_ERROR)?;
        let rows = plans
            .into_iter()
            .filter(|plan| scheduled_on(plan, now.weekday()))
            .map(|plan| {
                let is_taken = taken.contains(&(plan.name.clone(), plan.time.clone()));
                MedicationItem {
                    taken: is_taken,
                    plan: MedicationPlan {
                        device: LOCAL_PLAN.into(),
                        compartment: 0,
                        name: plan.name,
                        quantity: plan.quantity,
                        unit: plan.unit,
                        time: plan.time,
                    },
                }
            });

        let mut groups: Vec<MedicationGroup> = Vec::new();
        for item in rows {
            if let Some(group) = groups
                .last_mut()
                .filter(|group| group.time == item.plan.time)
            {
                group.pending += u32::from(!item.taken);
                group.items.push(item);
            } else {
                groups.push(MedicationGroup {
                    time: item.plan.time.clone(),
                    pending: u32::from(!item.taken),
                    items: vec![item],
                });
            }
        }
        Ok(MedicationDay { date, groups })
    }

    pub fn confirm_medication(&self, date: &str, plans: &[MedicationPlan]) -> HealthResult<()> {
        let now = Local::now();
        if now.format("%F").to_string() != date {
            return Err("日期已变化，请重新选择今天的提醒".into());
        }
        let Some(first) = plans.first() else {
            return Err("请勾选实际已服的药品".into());
        };
        if plans.iter().any(|plan| plan.time != first.time) {
            return Err("请按同一服药时间确认药品".into());
        }

        let taken_time = now.format("%T").to_string();
        let mut connection = self.open()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE_ERROR)?;
        let schedule = read_schedule(&transaction)?;
        for plan in plans {
            let already_taken = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM health_medication WHERE date = ?1 AND time = ?2 AND name = ?3)",
                params![date, plan.time, plan.name], |row| row.get::<_, bool>(0),
            ).map_err(|_| STORAGE_ERROR)?;
            if already_taken {
                continue;
            }
            if !schedule.iter().any(|current| {
                current.name == plan.name
                    && current.time == plan.time
                    && current.quantity == plan.quantity
                    && current.unit == plan.unit
                    && scheduled_on(current, now.weekday())
            }) {
                return Err("用药计划已变化，请刷新后重新确认".into());
            }
            transaction.execute(
                "INSERT INTO health_medication (device, compartment, name, quantity, unit, time, date, taken_time)
                 VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![LOCAL_PLAN, plan.name, plan.quantity, plan.unit, plan.time, date, taken_time],
            ).map_err(|_| STORAGE_ERROR)?;
        }
        transaction.commit().map_err(|_| STORAGE_ERROR)?;
        Ok(())
    }

    pub fn medication_records(&self) -> HealthResult<Vec<MedicationRecord>> {
        let connection = self.open()?;
        let mut statement = connection
            .prepare(
                "SELECT device, compartment, name, quantity, unit, time, date, taken_time
               FROM health_medication ORDER BY date DESC, taken_time DESC, device, compartment",
            )
            .map_err(|_| STORAGE_ERROR)?;
        let rows = statement
            .query_map([], |row| {
                Ok(MedicationRecord {
                    plan: read_plan(row)?,
                    date: row.get(6)?,
                    taken_time: row.get(7)?,
                })
            })
            .map_err(|_| STORAGE_ERROR)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| STORAGE_ERROR.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(device: &str, compartment: u32, name: &str) -> MedicationPlan {
        MedicationPlan {
            device: device.into(),
            compartment,
            name: name.into(),
            quantity: 1.0,
            unit: "片".into(),
            time: "10:00".into(),
        }
    }

    #[test]
    fn groups_plans_and_records_partial_confirmation_atomically() {
        let path = std::env::temp_dir().join(format!("loki-medication-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let health = Health::new(path.join("health.db"));
        health.register_pillbox("12345678").unwrap();
        health.register_pillbox(" 12345678 ").unwrap();
        let devices = health.devices().unwrap();
        assert_eq!(devices.len(), 1);
        let device = &devices[0].stable_id;
        health
            .save_medication_plan(plan(device, 1, "钙片"))
            .unwrap();
        health
            .save_medication_plan(plan(device, 2, "维生素"))
            .unwrap();
        let day = health.medication_day().unwrap();
        assert_eq!(day.groups.len(), 1);
        assert_eq!(day.groups[0].pending, 2);
        assert!(
            health
                .confirm_medication("2000-01-01", &[plan(device, 1, "钙片")])
                .is_err()
        );
        assert!(
            health
                .confirm_medication(
                    &day.date,
                    &[plan(device, 1, "钙片"), plan(device, 2, "旧药品")]
                )
                .is_err()
        );
        assert!(health.medication_records().unwrap().is_empty());
        for _ in 0..2 {
            health
                .confirm_medication(&day.date, &[plan(device, 1, "钙片")])
                .unwrap();
        }
        assert_eq!(health.medication_day().unwrap().groups[0].pending, 1);
        health.clear_medication_plan(device, 1).unwrap();
        assert_eq!(health.medication_plans().unwrap().len(), 1);
        let history = health.medication_records().unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].plan.name, "钙片");
        std::fs::remove_dir_all(path).unwrap();
    }
}
