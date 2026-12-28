//! Against a stand-in that answers as Jellyfin 12.4 did when it was tried.
use super::*;
use axum::{body::to_bytes, extract::RawQuery, response::IntoResponse, routing::any};
use sqlx::sqlite::SqlitePoolOptions;
use std::sync::Mutex as Plain;

#[derive(Default)]
struct Fake {
    libraries: Vec<(String, String, Vec<String>)>,
    users: Vec<Value>,
    passwords: BTreeMap<String, String>,
    scans: u32,
    /// How often libraries are still listed without an ID after a rename.
    unnamed: u32,
    refuse_login: bool,
}
type Shared = Arc<Plain<Fake>>;

fn id_of(name: &str) -> String {
    jadro_common::digest(name)[..32].to_owned()
}
const FOLDERS: [&str; 5] = [
    "/media/movies",
    "/media/series",
    "/media/kids",
    "/media/kids/films",
    "/media/.hidden",
];

async fn answer(
    State(fake): State<Shared>,
    method: Method,
    uri: axum::http::Uri,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let mut fake = fake.lock().unwrap();
    let query: BTreeMap<String, String> =
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let ask = |key: &str| query.get(key).cloned().unwrap_or_default();
    let path = uri.path().to_owned();
    let done = StatusCode::NO_CONTENT.into_response();
    let gone = StatusCode::NOT_FOUND.into_response();
    let sign_in = path == "/Users/AuthenticateByName";
    let known = headers["authorization"]
        .to_str()
        .unwrap()
        .ends_with(r#"Token="managertoken""#);
    if !sign_in && !known {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/Library/VirtualFolders") => {
            let unnamed = fake.unnamed > 0;
            fake.unnamed = fake.unnamed.saturating_sub(1);
            let list: Vec<_> = fake.libraries.iter().map(|(name, kind, places)| {
                let mut item = json!({"Name":name,"CollectionType":kind,"Locations":places});
                if !unnamed { item["ItemId"] = id_of(name).into(); }
                item
            }).collect();
            Json(list).into_response()
        }
        ("POST", "/Library/VirtualFolders") => {
            let places = body["LibraryOptions"]["PathInfos"].as_array().unwrap();
            let places = places.iter().map(|p| p["Path"].as_str().unwrap().to_owned()).collect();
            fake.libraries.push((ask("name"), ask("collectionType"), places));
            done
        }
        ("DELETE", "/Library/VirtualFolders") => {
            fake.libraries.retain(|(name, ..)| *name != ask("name"));
            done
        }
        ("POST", "/Library/VirtualFolders/Name") => {
            fake.unnamed = 2;
            let (old, new) = (ask("name"), ask("newName"));
            fake.libraries.iter_mut().filter(|l| l.0 == old).for_each(|l| l.0 = new.clone());
            done
        }
        ("POST", "/Library/VirtualFolders/Paths") => {
            let name = body["Name"].as_str().unwrap();
            let place = body["Path"].as_str().unwrap().to_owned();
            fake.libraries.iter_mut().find(|l| l.0 == name).unwrap().2.push(place);
            done
        }
        ("DELETE", "/Library/VirtualFolders/Paths") => {
            let (name, place) = (ask("name"), ask("path"));
            fake.libraries.iter_mut().find(|l| l.0 == name).unwrap().2.retain(|p| *p != place);
            done
        }
        ("GET", "/Environment/DirectoryContents") => {
            let within = ask("path");
            if within != "/media" && !FOLDERS.contains(&within.as_str()) { return gone; }
            let list: Vec<_> = FOLDERS.iter()
                .filter_map(|f| Some((f, f.strip_prefix(&format!("{within}/"))?)))
                .filter(|(_, rest)| !rest.contains('/'))
                .map(|(f, rest)| json!({"Name":rest,"Path":f,"Type":"Directory"})).collect();
            Json(list).into_response()
        }
        ("GET", "/Users") => Json(fake.users.clone()).into_response(),
        ("POST", "/Users/New") => {
            let name = body["Name"].as_str().unwrap().to_owned();
            fake.passwords.insert(name.clone(), body["Password"].as_str().unwrap().into());
            let user = json!({"Id":id_of(&name),"Name":name,"Policy":{"EnableAllFolders":true,"EnabledFolders":[],"AuthenticationProviderId":"kept"}});
            fake.users.push(user.clone());
            Json(user).into_response()
        }
        ("POST", "/Users/AuthenticateByName") => {
            let name = body["Username"].as_str().unwrap();
            let limited = fake.users.iter().any(|u| u["Name"] == name && u["Policy"]["EnableAllFolders"] == false);
            assert!(limited, "signed in before it was limited");
            if fake.refuse_login || body["Pw"] != fake.passwords[name].as_str() {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(json!({"AccessToken":format!("token-{}", &id_of(name)[..6])})).into_response()
        }
        ("GET", "/Items") => Json(json!({"Items":[],"TotalRecordCount":3})).into_response(),
        ("POST", "/Library/Refresh") => {
            fake.scans += 1;
            done
        }
        ("GET", "/ScheduledTasks") => Json(json!([{"Key":"Other","State":"Idle"},
            {"Key":"RefreshLibrary","State":"Idle","LastExecutionResult":{"Status":"Completed","EndTimeUtc":format!("t{}", fake.scans)}}])).into_response(),
        ("POST", p) if p.ends_with("/Policy") => {
            let id = p.split('/').nth(2).unwrap().to_owned();
            fake.users.iter_mut().find(|u| u["Id"] == id).unwrap()["Policy"] = body;
            done
        }
        ("DELETE", p) if p.starts_with("/Users/") => {
            let id = p.split('/').nth(2).unwrap().to_owned();
            fake.users.retain(|u| u["Id"] != id);
            done
        }
        _ => panic!("unexpected {method} {uri}"),
    }
}

struct Stage {
    state: Libraries,
    fake: Shared,
    owner: (Uuid, HeaderMap),
    anna: (Uuid, HeaderMap),
    ben: (Uuid, HeaderMap),
    files: PathBuf,
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
    }
}

async fn operator(db: &SqlitePool, name: &str, role: &str) -> (Uuid, HeaderMap) {
    let (id, token) = (Uuid::new_v4(), jadro_common::token());
    sqlx::query("INSERT INTO operators(id,username,role,password_hash) VALUES(?,?,?,'fixture')")
        .bind(id.to_string())
        .bind(name)
        .bind(role)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sessions(token_hash,operator_id,expires_at) VALUES(?,?,unixepoch()+600)",
    )
    .bind(jadro_common::digest(&token))
    .bind(id.to_string())
    .execute(db)
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    (id, headers)
}

async fn stage() -> Stage {
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    jadro_database::MIGRATOR.run(&db).await.unwrap();
    let owner = operator(&db, "owner", "admin").await;
    let anna = operator(&db, "anna", "member").await;
    let ben = operator(&db, "ben", "member").await;
    let fake = Shared::default();
    // The owner was linked by hand and sees everything, as on the first servers.
    let watcher = id_of("owner-watches");
    fake.lock().unwrap().users.push(
        json!({"Id":watcher,"Name":"owner-watches","Policy":{"EnableAllFolders":true,"EnabledFolders":[],"Extra":7}}),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let app: Router = Router::new().fallback(any(answer)).with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let files = std::env::temp_dir().join(format!("jadro-media-{}", Uuid::new_v4()));
    std::fs::create_dir(&files).unwrap();
    std::fs::write(files.join("admin"), r#"{"token":"managertoken"}"#).unwrap();
    let bindings = json!({owner.0.to_string():{"jellyfin_user_id":watcher,"token":"byhand"}});
    std::fs::write(files.join("bindings"), bindings.to_string()).unwrap();
    let state = Libraries {
        identity: Identity::new(db.clone(), String::new(), None).unwrap(),
        db,
        jellyfin: Jellyfin {
            address,
            admin_file: files.join("admin"),
        },
        bindings: files.join("bindings"),
        roots: Roots::new("/media"),
        change: Arc::default(),
    };
    Stage {
        state,
        fake,
        owner,
        anna,
        ben,
        files,
    }
}

impl Stage {
    async fn make(&self, title: &str, folder: &str, people: &[Uuid]) -> Reply<Uuid> {
        let input = Create {
            title: title.into(),
            kind: Kind::Movies,
            folders: vec![folder.into()],
            people: people.iter().copied().collect(),
        };
        let (_, Json(made)) =
            create(State(self.state.clone()), self.owner.1.clone(), Json(input)).await?;
        Ok(Uuid::parse_str(made["id"].as_str().unwrap()).unwrap())
    }
    async fn seen(&self) -> Value {
        setup(State(self.state.clone()), self.owner.1.clone())
            .await
            .unwrap()
            .0
    }
    async fn edit(&self, id: Uuid, title: Option<&str>, folders: Option<&[&str]>) -> Reply<Uuid> {
        let input = Change {
            title: title.map(str::to_owned),
            folders: folders.map(|list| list.iter().map(|f| (*f).to_owned()).collect()),
        };
        let owner = self.owner.1.clone();
        let Json(now) = change(State(self.state.clone()), owner, Path(id), Json(input)).await?;
        Ok(Uuid::parse_str(now["id"].as_str().unwrap()).unwrap())
    }
    async fn give(&self, id: Uuid, people: &[Uuid]) -> Reply<StatusCode> {
        let input = People {
            people: people.iter().copied().collect(),
        };
        share(
            State(self.state.clone()),
            self.owner.1.clone(),
            Path(id),
            Json(input),
        )
        .await
    }
    fn sees(&self, seen: &Value, title: &str, person: Uuid) -> bool {
        let library = seen["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["title"] == title)
            .unwrap();
        library["people"]
            .as_array()
            .unwrap()
            .contains(&person.to_string().into())
    }
}
fn status<T>(result: Reply<T>) -> u16 {
    result.err().map_or(200, |fault| fault.status.as_u16())
}

#[tokio::test]
async fn a_library_is_seen_by_exactly_the_people_chosen() {
    let s = stage().await;
    let (owner, anna, ben) = (s.owner.0, s.anna.0, s.ben.0);
    let films = s.make("Films", "movies", &[owner, anna]).await.unwrap();
    let kids = s.make("Kids", "kids", &[owner, anna, ben]).await.unwrap();
    let seen = s.seen().await;
    assert!(s.sees(&seen, "Films", anna) && !s.sees(&seen, "Films", ben));
    assert!(s.sees(&seen, "Kids", ben) && s.sees(&seen, "Kids", owner));
    assert_eq!(seen["libraries"][0]["folders"], json!(["movies"]));
    assert_eq!(seen["libraries"][0]["count"], 3);
    assert!(!seen.to_string().contains("token") && !seen.to_string().contains("/media"));

    // Somebody who saw everything keeps the rest when one library is taken away.
    s.give(films, &[]).await.unwrap();
    let seen = s.seen().await;
    assert!(!s.sees(&seen, "Films", owner) && s.sees(&seen, "Kids", owner));
    assert!(!s.sees(&seen, "Films", anna) && s.sees(&seen, "Kids", anna));
    {
        let fake = s.fake.lock().unwrap();
        assert_eq!(fake.users[0]["Policy"]["Extra"], 7, "nothing else changed");
        assert_eq!(fake.users.len(), 3, "one account per person");
    }
    assert!(
        made_link(&s.state.db, &anna.to_string())
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        made_link(&s.state.db, &owner.to_string())
            .await
            .unwrap()
            .is_none()
    );
    s.give(kids, &[Uuid::new_v4()]).await.unwrap_err();
    assert!(s.sees(&s.seen().await, "Kids", ben), "nothing changed");
}

#[tokio::test]
async fn renaming_keeps_access_and_removing_ends_it() {
    let s = stage().await;
    let films = s.make("Films", "movies", &[s.anna.0]).await.unwrap();
    let ours = s.edit(films, Some(" Our Films "), None).await.unwrap();
    assert_ne!(films, ours);
    let seen = s.seen().await;
    assert!(s.sees(&seen, "Our Films", s.anna.0) && !s.sees(&seen, "Our Films", s.ben.0));
    assert_eq!(status(s.edit(films, Some("Late"), None).await), 404);
    // A new library with an old name gets the old ID, but not its people.
    s.edit(ours, Some("Films"), None).await.unwrap();
    remove(State(s.state.clone()), s.owner.1.clone(), Path(films))
        .await
        .unwrap();
    let again = s.make("Films", "movies", &[]).await.unwrap();
    assert_eq!(again, films);
    assert!(!s.sees(&s.seen().await, "Films", s.anna.0));
}

#[tokio::test]
async fn folders_stay_below_the_ones_for_media_and_belong_to_one_library() {
    let s = stage().await;
    let films = s.make("Films", "movies", &[]).await.unwrap();
    for bad in [
        "",
        "..",
        "../etc",
        "movies/../../etc",
        "/etc",
        "a\\b",
        "nope",
        "movies/",
    ] {
        assert_eq!(status(s.make("New", bad, &[]).await), 422, "{bad}");
    }
    assert_eq!(status(s.make("New", "movies", &[]).await), 409);
    assert_eq!(status(s.make("films", "kids", &[]).await), 409, "same name");
    for bad in ["", " ", ".x", "a/b", "a:b", "x.", &"x".repeat(61)] {
        assert_eq!(status(s.make(bad, "kids", &[]).await), 422, "{bad}");
    }
    assert_eq!(status(s.edit(films, None, Some(&[])).await), 422);
    assert_eq!(
        status(s.edit(films, None, Some(&["kids", "kids/films"])).await),
        422
    );
    s.edit(films, None, Some(&["movies", "kids/films"]))
        .await
        .unwrap();
    assert_eq!(
        status(s.make("Kids", "kids", &[]).await),
        409,
        "one lies in it"
    );
    s.edit(films, None, Some(&["kids/films"])).await.unwrap();
    assert_eq!(
        s.seen().await["libraries"][0]["folders"],
        json!(["kids/films"])
    );
    let look = |parent: Option<&str>| {
        let browse = Browse {
            parent: parent.map(str::to_owned),
        };
        folders(State(s.state.clone()), s.owner.1.clone(), Query(browse))
    };
    assert_eq!(
        look(None).await.unwrap().0["items"],
        json!(["kids", "movies", "series"])
    );
    assert_eq!(
        look(Some("kids")).await.unwrap().0["items"],
        json!(["kids/films"])
    );
    assert_eq!(status(look(Some("../etc")).await), 404);
    assert_eq!(status(look(Some("nope")).await), 404);
}

#[tokio::test]
async fn only_administrators_and_only_with_the_hosts_permission() {
    let s = stage().await;
    let app: Router = router(s.state.clone());
    let films = s.make("Films", "movies", &[s.anna.0]).await.unwrap();
    let one = format!("/v1/media/libraries/{films}");
    let people = format!("{one}/people");
    let routes = [
        ("GET", "/v1/media/setup", ""),
        ("GET", "/v1/media/folders", ""),
        (
            "POST",
            "/v1/media/libraries",
            r#"{"title":"X","kind":"movies","folders":["kids"]}"#,
        ),
        ("PATCH", &one, r#"{"title":"X"}"#),
        ("DELETE", &one, ""),
        ("PUT", &people, r#"{"people":[]}"#),
        ("POST", "/v1/media/scan", ""),
    ];
    let send = async |method: &str, path: &str, body: &str, who: &HeaderMap| {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_owned()))
            .unwrap();
        request.headers_mut().extend(who.clone());
        tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap()
    };
    for (method, path, body) in routes {
        assert_eq!(
            send(method, path, body, &s.anna.1).await.status(),
            403,
            "{method} {path}"
        );
        assert_eq!(
            send(method, path, body, &HeaderMap::new()).await.status(),
            401,
            "{method} {path}"
        );
    }
    assert_eq!(s.fake.lock().unwrap().libraries.len(), 1);
    std::fs::write(s.files.join("admin"), r#"{"token":"revoked"}"#).unwrap();
    let refused = send("GET", "/v1/media/setup", "", &s.owner.1).await;
    assert_eq!(refused.status(), 503);
    let text = to_bytes(refused.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&text).contains("Set it up again"));
    std::fs::remove_file(s.files.join("admin")).unwrap();
    assert_eq!(status(s.give(films, &[]).await), 503);
}

#[tokio::test]
async fn a_failed_link_leaves_no_account_and_a_deleted_one_is_made_again() {
    let s = stage().await;
    let films = s.make("Films", "movies", &[]).await.unwrap();
    s.fake.lock().unwrap().refuse_login = true;
    assert_eq!(status(s.give(films, &[s.anna.0]).await), 502);
    assert_eq!(s.fake.lock().unwrap().users.len(), 1);
    assert!(
        made_link(&s.state.db, &s.anna.0.to_string())
            .await
            .unwrap()
            .is_none()
    );
    s.fake.lock().unwrap().refuse_login = false;
    s.give(films, &[s.anna.0]).await.unwrap();
    s.fake.lock().unwrap().users.truncate(1);
    s.give(films, &[s.anna.0]).await.unwrap();
    assert!(s.sees(&s.seen().await, "Films", s.anna.0));
}

#[tokio::test]
async fn a_scan_is_waited_for() {
    let s = stage().await;
    scan(State(s.state.clone()), s.owner.1.clone())
        .await
        .unwrap();
    wait_for_scan(&s.state.jellyfin, Duration::from_millis(5))
        .await
        .unwrap();
    assert_eq!(s.fake.lock().unwrap().scans, 2);
}

#[test]
fn several_media_folders_are_told_apart_by_name() {
    let one = Roots::new("/media");
    assert_eq!(one.path("kids/films").as_deref(), Some("/media/kids/films"));
    assert_eq!(one.name("/media/kids").as_deref(), Some("kids"));
    assert_eq!(one.name("/media"), None);
    assert_eq!(one.name("/mediator/x"), None);
    let two = Roots::new("/media:/srv/drive/ : relative");
    assert_eq!(two.0, ["/media", "/srv/drive"]);
    assert_eq!(two.path("drive/Films").as_deref(), Some("/srv/drive/Films"));
    assert_eq!(two.path("other/Films"), None);
    assert_eq!(two.name("/srv/drive/Films").as_deref(), Some("drive/Films"));
    assert_eq!(two.name("/media").as_deref(), Some("media"));
    assert!(overlap("/a/b", "/a") && overlap("/a", "/a") && !overlap("/ab", "/a"));
}
