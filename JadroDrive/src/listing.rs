use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    DriveAuth, DriveState, MAX_LIST_ENTRIES,
    error::{Api, ApiError, fs_error},
    paths::{checked_path, open_directory},
};

const MAX_SEARCH_DEPTH: u32 = 16;

#[derive(Deserialize)]
pub(crate) struct Listing {
    #[serde(default)]
    pub(crate) path: String,
    pub(crate) after: Option<String>,
    contains: Option<String>,
    pub(crate) limit: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct SearchQuery {
    #[serde(default)]
    path: String,
    contains: String,
    after: Option<String>,
    limit: Option<u32>,
    max_depth: Option<u32>,
}

pub(crate) fn list_directory(dir: &Dir, query: &Listing) -> Api<Value> {
    let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
    let mut result = BTreeMap::new();
    let filter = query.contains.as_deref().unwrap_or_default().to_lowercase();
    for (index, entry) in dir.entries().map_err(fs_error)?.enumerate() {
        if index >= MAX_LIST_ENTRIES {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
        }
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if query.after.as_ref().is_some_and(|after| &name <= after)
            || (!filter.is_empty() && !name.to_lowercase().contains(&filter))
        {
            continue;
        }
        if !entry
            .file_type()
            .is_ok_and(|kind| kind.is_file() || kind.is_dir())
        {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Some(item) = entry_details(&name, &metadata) else {
            continue;
        };
        result.insert(name, item);
        if result.len() > limit {
            result.pop_last();
        }
    }
    Ok(
        json!({"next_after":result.last_key_value().map(|(name,_)|name), "items":result.into_values().collect::<Vec<_>>()}),
    )
}

fn entry_details(name: &str, metadata: &cap_std::fs::Metadata) -> Option<Value> {
    let kind = if metadata.is_dir() {
        "directory"
    } else if metadata.is_file() {
        "file"
    } else {
        return None;
    };
    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|value| value.into_std().duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| time.as_secs());
    Some(json!({"name":name,"kind":kind,"size":metadata.len(),"modified_at":modified_at}))
}

struct Search {
    filter: String,
    after: Option<String>,
    limit: usize,
    remaining: usize,
    results: BTreeMap<String, Value>,
}

impl Search {
    fn scan(&mut self, directory: &Dir, prefix: &str, depth: u32) -> Api<()> {
        for entry in directory.entries().map_err(fs_error)? {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
            let entry = entry.map_err(fs_error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if checked_path(&name, false).is_err() {
                continue;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if path.len() > 1024 {
                continue;
            }
            let Ok(metadata) = directory.symlink_metadata(&name) else {
                continue;
            };
            #[cfg(unix)]
            {
                use cap_std::fs::MetadataExt;
                if metadata.is_file() && metadata.nlink() != 1 {
                    continue;
                }
            }
            if self.after.as_ref().is_none_or(|after| &path > after)
                && name.to_lowercase().contains(&self.filter)
                && let Some(mut item) = entry_details(&name, &metadata)
            {
                item["path"] = json!(path);
                self.results.insert(path.clone(), item);
                if self.results.len() > self.limit + 1 {
                    self.results.pop_last();
                }
            }
            if depth > 1
                && metadata.is_dir()
                && let Ok(child) = directory.open_dir_nofollow(&name)
            {
                self.scan(&child, &path, depth - 1)?;
            }
        }
        Ok(())
    }

    fn page(mut self) -> Value {
        let next_after = if self.results.len() > self.limit {
            self.results.pop_last();
            self.results.last_key_value().map(|(path, _)| path.clone())
        } else {
            None
        };
        json!({"next_after":next_after,"items":self.results.into_values().collect::<Vec<_>>()})
    }
}

pub(crate) async fn entries<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, true)?;
    drive
        .work(actor, false, move |workspace| {
            let dir = open_directory(&workspace.files()?, &path)?;
            list_directory(&dir, &query).map(Json)
        })
        .await
}

pub(crate) async fn search<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, true)?;
    let filter = query.contains.trim();
    let depth = query.max_depth.unwrap_or(8);
    let limit = query.limit.unwrap_or(50);
    if filter.is_empty()
        || filter.len() > 255
        || filter.chars().any(char::is_control)
        || !(1..=MAX_SEARCH_DEPTH).contains(&depth)
        || !(1..=100).contains(&limit)
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if let Some(after) = query.after.as_deref() {
        let cursor = checked_path(after, false)?;
        if !query.path.is_empty() && (!cursor.starts_with(&path) || cursor == path) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
    }
    let mut search = Search {
        filter: filter.to_lowercase(),
        after: query.after,
        limit: limit as usize,
        remaining: MAX_LIST_ENTRIES,
        results: BTreeMap::new(),
    };
    drive
        .work(actor, false, move |workspace| {
            let directory = open_directory(&workspace.files()?, &path)?;
            search.scan(&directory, &query.path, depth)?;
            Ok(Json(search.page()))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct SearchFixture(PathBuf);

    impl SearchFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("jadro-search-{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn open(&self) -> Dir {
            Dir::open_ambient_dir(&self.0, ambient_authority()).unwrap()
        }
    }

    impl Drop for SearchFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn recursive_search_paginates_in_path_order_and_honors_work_bounds() {
        let fixture = SearchFixture::new();
        let directory = fixture.open();
        directory.create_dir_all("a/inner").unwrap();
        directory.write("a/inner/Report.txt", "nested").unwrap();
        directory.write("a/report.txt", "first page").unwrap();
        directory.write("z-report.txt", "root").unwrap();
        let select = |after: Option<&str>, remaining| Search {
            filter: "report".into(),
            after: after.map(str::to_owned),
            limit: 1,
            remaining,
            results: BTreeMap::new(),
        };
        let mut first = select(None, MAX_LIST_ENTRIES);
        assert!(first.scan(&directory, "", 2).is_ok());
        let first = first.page();
        assert_eq!(first["items"][0]["path"], "a/report.txt");
        assert_eq!(first["next_after"], "a/report.txt");
        let mut second = select(first["next_after"].as_str(), MAX_LIST_ENTRIES);
        assert!(second.scan(&directory, "", 2).is_ok());
        let second = second.page();
        assert_eq!(second["items"][0]["path"], "z-report.txt");
        assert!(second["next_after"].is_null());
        let mut deeper = select(None, MAX_LIST_ENTRIES);
        assert!(deeper.scan(&directory, "", 3).is_ok());
        assert_eq!(deeper.page()["items"][0]["path"], "a/inner/Report.txt",);
        let mut limited = select(None, 1);
        assert!(matches!(
            limited.scan(&directory, "", 3),
            Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn recursive_search_skips_symlinks_and_multiply_linked_files() {
        let fixture = SearchFixture::new();
        let outside = SearchFixture::new();
        let directory = fixture.open();
        let outside_dir = outside.open();
        outside_dir.write("report.txt", "outside").unwrap();
        std::os::unix::fs::symlink(&outside.0, fixture.0.join("report-directory")).unwrap();
        std::os::unix::fs::symlink(
            outside.0.join("report.txt"),
            fixture.0.join("report-link.txt"),
        )
        .unwrap();
        std::fs::hard_link(
            outside.0.join("report.txt"),
            fixture.0.join("report-hard-link.txt"),
        )
        .unwrap();
        directory.write("report-local.txt", "inside").unwrap();

        let mut search = Search {
            filter: "report".into(),
            after: None,
            limit: 10,
            remaining: MAX_LIST_ENTRIES,
            results: BTreeMap::new(),
        };
        assert!(search.scan(&directory, "", MAX_SEARCH_DEPTH).is_ok());
        let page = search.page();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["path"], "report-local.txt");
    }
}
