use super::*;
use chrono::{Local, TimeZone};
use serde_json::json;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("loki-xbloom-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn workspace(&self) -> crate::Workspace {
        crate::Workspace::open(crate::WorkspaceOptions::new(&self.0)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn old_recipe() -> Value {
    json!({
        "id": "recipe",
        "storage": "library",
        "table_id": "123",
        "data": {
            "title": "Daily Brew",
            "origin": "卡哈玛卡",
            "process": "水洗",
            "flavor_notes": "烤苹果",
            "tags": ["浅烘"],
            "brewing": { "dose_g": 15.5, "cup_type": "xpod" },
            "pours": [{ "temperature_c": 93 }]
        }
    })
}

#[test]
fn old_cache_preserves_recipe_details_and_search_matches_individual_fields() {
    let fixture = Fixture::new();
    let path = fixture.0.join("recipes.json");
    let payload = json!({"api_version": "1", "recipes": [old_recipe()]});
    assert!(Snapshot::read(&path).unwrap().is_none());
    save_json(&path, &payload).unwrap();
    let snapshot = Snapshot::read(&path).unwrap().unwrap();
    let recipe = &snapshot.recipes[0];
    assert_eq!(recipe.data.parameters.brewing.dose_g, Some(15.5));
    assert_eq!(recipe.data.parameters.pours[0].temperature_c, Some(93.0));
    assert_eq!(recipe.data.parameters.brewing.cup_type, Some(CupType::XPod));
    for query in ["daily", "卡哈玛", "水洗", "烤苹果", "浅烘"] {
        assert!(recipe.matches(query));
    }
    assert!(!recipe.matches("brew 卡哈玛卡"));
    assert!(
        serde_json::to_value(recipe)
            .unwrap()
            .get("table_id")
            .is_none()
    );
    let summary = recipe.clone().into_summary();
    assert_eq!(summary.pour_count, 1);
    let duplicate = json!({"api_version": "1", "recipes": [old_recipe(), old_recipe()]});
    assert!(Snapshot::parse(duplicate).is_err());
    assert_eq!(Snapshot::read(&path).unwrap().unwrap(), snapshot);
}

#[test]
fn failed_pull_keeps_existing_cache_and_search_works_without_a_connection() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let xbloom = workspace.open_xbloom(fixture.0.join("cofee")).unwrap();
    let id = iroh::SecretKey::generate().public();
    let path = xbloom.path(&id.to_string());
    save_json(
        &path,
        &json!({"api_version": "1", "recipes": [old_recipe()]}),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert!(matches!(
        runtime.block_on(xbloom.sync()),
        Err(XbloomError::Remote {
            error: ResponsError::NotConfigured(_)
        })
    ));
    workspace.set_local_network_available(false);
    let service = crate::network::Service::new(
        iroh::SecretKey::generate(),
        id,
        "http://127.0.0.1:9/".into(),
        "test".into(),
    )
    .unwrap();
    workspace.network().set_service(service).unwrap();
    let results = runtime
        .block_on(xbloom.search("  DAILY  "))
        .unwrap()
        .unwrap();
    assert_eq!(results[0].id, "recipe");
    assert!(
        runtime
            .block_on(xbloom.search("不存在"))
            .unwrap()
            .unwrap()
            .is_empty()
    );
    let recipe = runtime.block_on(xbloom.recipe("recipe")).unwrap().unwrap();
    assert_eq!(recipe.data.parameters.pours[0].temperature_c, Some(93.0));
    assert!(runtime.block_on(xbloom.recipe("缺少")).unwrap().is_none());
    workspace.clear_service();
    assert!(runtime.block_on(xbloom.search("")).unwrap().is_none());
}

fn brew_time(day: u32, hour: u32) -> u64 {
    Local
        .with_ymd_and_hms(2026, 11, day, hour, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis() as u64
}

fn manual_brew(title: &str, brewed_at: u64) -> NewBrewLog {
    NewBrewLog {
        title: title.into(),
        brewed_at,
        method: BrewMethod::Manual,
        recipe_snapshot: None,
        used_parameters: None,
    }
}

#[tokio::test]
async fn brew_logs_keep_daily_files_and_independent_snapshots_across_reopening() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let xbloom = workspace.open_xbloom(fixture.0.join("cofee")).unwrap();
    let snapshot = Snapshot::parse(json!({"api_version": "1", "recipes": [old_recipe()]})).unwrap();
    let recipe = snapshot.recipes.into_iter().next().unwrap();
    let mut used = recipe.data.parameters.clone();
    used.pours[0].temperature_c = Some(91.0);
    assert!(xbloom.brew_logs(5).await.unwrap().is_empty());

    let first = xbloom
        .add_brew_log(NewBrewLog {
            title: "试冲".into(),
            brewed_at: brew_time(26, 13),
            method: BrewMethod::Studio,
            recipe_snapshot: Some(recipe),
            used_parameters: Some(used),
        })
        .await
        .unwrap();
    let (latest, earliest) = tokio::join!(
        xbloom.add_brew_log(manual_brew("  手冲二  ", brew_time(27, 13))),
        xbloom.add_brew_log(manual_brew("手冲一", brew_time(26, 12))),
    );
    let latest = latest.unwrap();
    earliest.unwrap();
    let logs = fixture.0.join("cofee/brew-logs");
    let earlier_day: Vec<BrewLog> = read_json(&logs.join("2026-11-26.json")).unwrap().unwrap();
    let later_day: Vec<BrewLog> = read_json(&logs.join("2026-11-27.json")).unwrap().unwrap();
    assert_eq!(earlier_day.len(), 2);
    assert_eq!(later_day.len(), 1);
    assert_eq!(latest.title, "手冲二");

    let (note_one, note_two) = tokio::join!(
        xbloom.add_brew_note(&first.id, " 较清甜 "),
        xbloom.add_brew_note(&first.id, "稍降水温"),
    );
    note_one.unwrap();
    note_two.unwrap();
    assert!(matches!(
        xbloom.add_brew_note(&first.id, " ").await,
        Err(XbloomError::InvalidInput { .. })
    ));
    assert!(matches!(
        xbloom.add_brew_note("missing", "备注").await,
        Err(XbloomError::NotFound { .. })
    ));
    assert!(matches!(
        xbloom.add_brew_log(manual_brew("无效时间", u64::MAX)).await,
        Err(XbloomError::InvalidInput { .. })
    ));
    drop(xbloom);
    drop(workspace);
    let workspace = fixture.workspace();
    let reopened = workspace.open_xbloom(fixture.0.join("cofee")).unwrap();
    let recent = reopened.brew_logs(2).await.unwrap();
    assert_eq!(recent[0].id, latest.id);
    assert_eq!(recent[1].id, first.id);
    let history = &recent[1];
    assert_eq!(
        history
            .recipe_snapshot
            .as_ref()
            .unwrap()
            .data
            .parameters
            .pours[0]
            .temperature_c,
        Some(93.0)
    );
    assert_eq!(
        history.used_parameters.as_ref().unwrap().pours[0].temperature_c,
        Some(91.0)
    );
    let mut notes: Vec<_> = history
        .notes
        .iter()
        .map(|note| note.text.as_str())
        .collect();
    notes.sort_unstable();
    assert_eq!(notes, ["稍降水温", "较清甜"]);
    assert!(reopened.brew_logs(0).await.unwrap().is_empty());
}
