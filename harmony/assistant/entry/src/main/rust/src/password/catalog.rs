use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::EntrySummary;

#[derive(Serialize)]
pub struct Catalog {
    total: usize,
    chips: Vec<String>,
    rows: Vec<Row>,
    directory_title: String,
    directory_rows: Vec<Row>,
    directories: Vec<String>,
}

#[derive(Serialize)]
struct Row {
    path: String,
    name: String,
    subtitle: String,
    directory: bool,
    count: usize,
    otp: bool,
    tinted: bool,
}

#[derive(Serialize)]
pub struct MatchRow {
    file: String,
    name: String,
    subtitle: String,
    tag: &'static str,
    tinted: bool,
}

type Summaries = BTreeMap<String, EntrySummary>;

pub(super) fn browse(
    entries: &[String],
    summaries: &Summaries,
    directory: &str,
    query: &str,
) -> Catalog {
    let mut chips = BTreeMap::new();
    let mut directories = BTreeSet::from([String::new()]);
    for file in entries {
        directories.insert(parent(file).to_owned());
        if let Some((top, _)) = file.split_once('/').filter(|(top, _)| is_app_name(top)) {
            *chips.entry(top.to_owned()).or_insert(0usize) += 1;
        }
    }
    let mut chips: Vec<_> = chips.into_iter().collect();
    chips.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let rows = if query.is_empty() {
        list(entries, summaries, "")
    } else {
        let needle = query.trim().to_lowercase();
        entries
            .iter()
            .filter(|file| !needle.is_empty() && file.to_lowercase().contains(&needle))
            .map(|file| entry_row(file, summaries, parent(file)))
            .collect()
    };
    Catalog {
        total: entries.len(),
        chips: chips.into_iter().map(|(name, _)| name).collect(),
        rows,
        directory_title: basename(directory).into(),
        directory_rows: if directory.is_empty() {
            Vec::new()
        } else {
            list(entries, summaries, directory)
        },
        directories: directories.into_iter().collect(),
    }
}

pub(super) fn matches(entries: &[String], summaries: &Summaries, app: &str) -> Vec<MatchRow> {
    let prefix = format!("{app}/");
    let mut hits: Vec<_> = entries
        .iter()
        .filter(|file| file.starts_with(&prefix))
        .map(|file| (parent(file) == app && title(file) == app, file))
        .collect();
    hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    hits.into_iter()
        .map(|(exact, file)| {
            let row = entry_row(file, summaries, parent(file));
            MatchRow {
                file: row.path,
                name: row.name,
                subtitle: row.subtitle,
                tag: if exact {
                    "应用名精确匹配"
                } else {
                    "同目录"
                },
                tinted: true,
            }
        })
        .collect()
}

fn list(entries: &[String], summaries: &Summaries, directory: &str) -> Vec<Row> {
    let prefix = if directory.is_empty() {
        String::new()
    } else {
        format!("{directory}/")
    };
    let mut directories = BTreeMap::new();
    let mut rows = Vec::new();
    for file in entries {
        let Some(rest) = file.strip_prefix(&prefix) else {
            continue;
        };
        if let Some((name, _)) = rest.split_once('/') {
            *directories.entry(name).or_insert(0usize) += 1;
        } else {
            let subtitle = if is_app_name(title(file)) {
                "应用条目"
            } else {
                ""
            };
            rows.push(entry_row(file, summaries, subtitle));
        }
    }
    rows.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    directories
        .into_iter()
        .map(|(name, count)| Row {
            path: format!("{prefix}{name}"),
            name: name.into(),
            subtitle: format!("目录 · {count} 个条目"),
            directory: true,
            count,
            otp: false,
            tinted: is_app_name(name),
        })
        .chain(rows)
        .collect()
}

fn entry_row(file: &str, summaries: &Summaries, fallback: &str) -> Row {
    let name = title(file);
    let summary = summaries.get(file);
    Row {
        path: file.into(),
        name: name.into(),
        subtitle: summary
            .and_then(|entry| entry.login.as_deref())
            .unwrap_or(fallback)
            .into(),
        directory: false,
        count: 0,
        otp: summary.is_some_and(|entry| entry.otp),
        tinted: is_app_name(name),
    }
}

fn parent(file: &str) -> &str {
    file.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn title(file: &str) -> &str {
    let name = basename(file);
    name.strip_suffix(".gpg").unwrap_or(name)
}

fn is_app_name(name: &str) -> bool {
    name.chars()
        .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_preserves_tree_search_and_application_matches() {
        let entries = [
            "微信/微信.gpg",
            "微信/小程序.gpg",
            "微信/其他/工作.gpg",
            "钉钉/钉钉.gpg",
            "github.com/User.gpg",
            "top.gpg",
        ]
        .map(str::to_owned);
        let summaries = BTreeMap::from([(
            "github.com/User.gpg".into(),
            EntrySummary {
                login: Some("测试用户".into()),
                otp: true,
            },
        )]);
        let catalog = browse(&entries, &summaries, "微信", "");
        assert_eq!(catalog.chips, ["微信", "钉钉"]);
        assert_eq!(catalog.total, 6);
        assert_eq!(
            catalog
                .rows
                .iter()
                .find(|row| row.path == "微信")
                .unwrap()
                .count,
            3
        );
        assert!(catalog.rows.first().unwrap().directory);
        assert!(!catalog.rows.last().unwrap().directory);
        assert_eq!(catalog.directory_rows[0].path, "微信/其他");
        let search = browse(&entries, &summaries, "", "USER");
        assert_eq!(search.rows.len(), 1);
        assert_eq!(search.rows[0].subtitle, "测试用户");
        assert!(search.rows[0].otp);
        let hits = matches(&entries, &summaries, "微信");
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].file, "微信/微信.gpg");
        assert!(matches(&entries, &summaries, "不存在").is_empty());
    }
}
