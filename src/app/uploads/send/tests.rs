//! This device's adds: the rules, then against the mirror's fake server (`live`).

use std::path::Path;

use super::{CHUNK, duration_seconds, kind_of, link_name, mime_of, on_disk, plain_chunks, skipped};
use crate::types::media::FileType;

#[test]
fn durations_are_whole_seconds() {
    assert_eq!(duration_seconds(6.4), Some(6));
    assert_eq!(duration_seconds(6.5), Some(7));
    // A clip under a second lasts: never 0.
    assert_eq!(duration_seconds(0.3), Some(1));
    assert_eq!(duration_seconds(0.0), None);
    assert_eq!(duration_seconds(-1.0), None);
    assert_eq!(duration_seconds(f64::NAN), None);
    assert_eq!(duration_seconds(f64::INFINITY), None);
    // An hour and a half.
    assert_eq!(duration_seconds(5400.2), Some(5400));
}

#[test]
fn leaves_out_what_systems_and_cameras_leave_beside_photos() {
    for name in [
        ".DS_Store",
        "IMG_1.THM",
        "desktop.ini",
        "photo.jpg.json",
        "x.ithmb",
    ] {
        assert!(skipped(Path::new(name)), "{name}");
    }
    for name in ["IMG_1.JPG", "clip.mov", "README", "archive.tar.gz"] {
        assert!(!skipped(Path::new(name)), "{name}");
    }
}

#[test]
fn types_and_kinds_come_from_the_extension() {
    assert_eq!(mime_of("IMG_1.JPG"), "image/jpeg");
    assert_eq!(mime_of("IMG_1.heic"), "image/heic");
    assert_eq!(mime_of("clip.MOV"), "video/quicktime");
    assert_eq!(mime_of("book.epub"), "application/epub+zip");
    assert_eq!(mime_of("noextension"), "application/octet-stream");
    assert_eq!(kind_of("image/heic"), FileType::Photo);
    assert_eq!(kind_of("video/mp4"), FileType::Video);
    assert_eq!(kind_of("application/pdf"), FileType::Book);
    assert_eq!(kind_of("application/zip"), FileType::Archive);
    assert_eq!(kind_of("application/octet-stream"), FileType::Other);
}

/// A photo past the decoder's bounds, in a format whose size its header reader does
/// not know: sent at its own size, not the scaled one.
#[cfg(feature = "photos")]
#[test]
fn a_huge_photo_keeps_its_own_size() {
    let image = image::RgbImage::from_pixel(9000, 10, image::Rgb([10, 200, 30]));
    let mut tiff = std::io::Cursor::new(Vec::new());
    image.write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
    let tiff = tiff.into_inner();
    assert_eq!(crate::app::photos::image_size(&tiff), None);
    let (size, jpeg) = super::thumbnail(&tiff).unwrap();
    assert_eq!(size, (9000, 10));
    let thumb = image::load_from_memory(&jpeg).unwrap();
    assert_eq!(thumb.width(), super::THUMB_SIDE);
}

#[test]
fn a_grid_filter_gives_its_tags_and_people() {
    use crate::app::filter::{MediaFilter, NamedRelation, Relation};

    let named = |relation| NamedRelation {
        relation,
        name: String::new(),
    };
    let filter = MediaFilter {
        relations: vec![
            named(Relation::Tag("t1".into())),
            named(Relation::Person("alice".into())),
            named(Relation::Serie("album".into())),
        ],
        ..Default::default()
    };
    let target = super::UploadTarget::with_filter("photos", &filter);
    assert_eq!(target.library, "photos");
    assert_eq!(target.tags, ["t1"]);
    assert_eq!(target.people, ["alice"]);
    assert_eq!(target.episode, None);
}

#[test]
fn files_and_links_follow_the_role_and_the_library() {
    use crate::app::uploads::{AddAccess, add_access};
    use crate::types::library::{LibraryRole, ServerLibraryForRead};

    let library =
        |roles: Option<Vec<LibraryRole>>, source: &str, crypt: bool| ServerLibraryForRead {
            roles,
            source: Some(source.into()),
            crypt: Some(crypt),
            ..Default::default()
        };
    let all = AddAccess {
        files: true,
        links: true,
    };
    assert_eq!(add_access(&library(None, "PathProvider", false)), all);
    assert_eq!(
        add_access(&library(
            Some(vec![LibraryRole::Write]),
            "PathProvider",
            false
        )),
        all
    );
    let none = AddAccess {
        files: false,
        links: false,
    };
    assert_eq!(
        add_access(&library(
            Some(vec![LibraryRole::Read]),
            "PathProvider",
            false
        )),
        none
    );
    let virtual_library = library(None, "virtual", false);
    assert_eq!(
        add_access(&virtual_library),
        AddAccess {
            files: false,
            links: true
        }
    );
    let encrypted = library(Some(vec![LibraryRole::Admin]), "PathProvider", true);
    assert_eq!(
        add_access(&encrypted),
        AddAccess {
            files: true,
            links: false
        }
    );
}

#[test]
fn a_link_is_named_by_its_last_part() {
    assert_eq!(
        link_name("https://files.example/a/clip.mp4?x=1"),
        "clip.mp4"
    );
    assert_eq!(link_name("https://site.example/post/123/"), "123");
    assert_eq!(link_name("https://site.example"), "site.example");
}

#[test]
fn a_file_is_read_outside_a_tokio_runtime() {
    use futures_util::{FutureExt as _, StreamExt as _};
    let dir = std::env::temp_dir().join(super::new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.bin");
    let bytes: Vec<u8> = (0..CHUNK + 10).map(|at| at as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    // No runtime: each read is done on the polling thread, so it ends at once.
    let file = on_disk(None, &path, |path| std::fs::File::open(path))
        .now_or_never()
        .unwrap()
        .unwrap();
    let chunks: Vec<Vec<u8>> = (plain_chunks(None, file).collect::<Vec<_>>())
        .now_or_never()
        .unwrap()
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks.concat(), bytes);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "sqlite")]
pub(crate) mod live {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use rs_plugin_common_interfaces::RsLink;

    use super::super::{FileInfos, SentFile, UploadTarget, VideoInfo, VideoReader};
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::app::uploads::{UploadStatus, Uploads};
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{
        FakeLibrary, FakeServer, TempDir, library_info, media, server_api, until,
    };
    use crate::transport::{Body, Method, Request, Response};
    use crate::types::media::FileEpisode;

    /// The answers of the fake server's routes a test needs, and the files it got.
    type Routes = Arc<dyn Fn(&Request) -> Option<Value> + Send + Sync>;

    struct Setup {
        _dir: TempDir,
        fake: Arc<FakeServer>,
        copy: ServerCopy,
        uploads: Uploads,
        files: TempDir,
    }

    impl Setup {
        /// A copy of an empty library `photos` (encrypted when `crypt`), its server
        /// answering `routes`, then a media for each file sent.
        async fn new(
            crypt: bool,
            routes: impl Fn(&Request) -> Option<Value> + Send + Sync + 'static,
        ) -> Setup {
            let dir = TempDir::new();
            let library = FakeLibrary::empty(library_info("photos", crypt));
            let fake = FakeServer::new(vec![library]);
            let routes: Routes = Arc::new(routes);
            *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
                let answer = routes(request).or_else(|| match request.path.as_str() {
                    "/libraries/photos/medias" if request.method == Method::Post => {
                        Some(media("added", 1, json!({})))
                    }
                    "/libraries/photos/medias/exist" => Some(json!({"exist": false})),
                    // Of the title it was sent to.
                    "/libraries/photos/medias/added/metadata" => {
                        Some(media("added", 1, json!({"movies": ["sent-to"]})))
                    }
                    _ => None,
                })?;
                Some(Ok(Response {
                    status: 200,
                    headers: vec![],
                    body: answer.to_string().into_bytes(),
                }))
            }));
            let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
                .await
                .unwrap();
            let api_fake = Arc::clone(&fake);
            copy.connect(async move { Ok::<_, Error>(server_api(api_fake)) });
            until("connected", async || {
                copy.mirror().library_api("photos").is_some()
            })
            .await;
            until("events", async || fake.has_event_stream()).await;
            let uploads = Uploads::open(copy.clone(), || {});
            Setup {
                _dir: dir,
                fake,
                copy,
                uploads,
                files: TempDir::new(),
            }
        }

        /// A file of the test's folder.
        fn file(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.files.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, data).unwrap();
            path
        }

        fn sent(&self) -> Vec<Request> {
            (self.fake.requests().into_iter())
                .filter(|r| r.method == Method::Post && r.path == "/libraries/photos/medias")
                .collect()
        }

        async fn ended(&self, count: usize) {
            until("ended", async || {
                let list = self.uploads.list();
                list.len() == count && list.iter().all(|u| u.status.ended())
            })
            .await;
        }
    }

    /// The parts of a multipart body, read with the parser the server uses: name, headers
    /// and bytes.
    pub(crate) async fn parts(body: &Body) -> Vec<(String, Vec<(String, String)>, Vec<u8>)> {
        let Body::Bytes { content_type, data } = body else {
            panic!("not a bytes body");
        };
        let boundary = multer::parse_boundary(content_type).unwrap();
        let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(data.clone())]);
        let mut multipart = multer::Multipart::new(stream, boundary);
        let mut parts = Vec::new();
        while let Some(field) = multipart.next_field().await.unwrap() {
            let name = field.name().unwrap_or_default().to_owned();
            let mut headers: Vec<(String, String)> = (field.headers().iter())
                .map(|(name, value)| {
                    (
                        name.to_string(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect();
            if let Some(filename) = field.file_name() {
                headers.push(("filename".into(), filename.to_owned()));
            }
            parts.push((name, headers, field.bytes().await.unwrap().to_vec()));
        }
        parts
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        (headers.iter())
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The SHA-256 of `data`, hex.
    fn sha256(data: &[u8]) -> String {
        use sha2::Digest as _;
        format!("{:x}", sha2::Sha256::digest(data))
    }

    #[tokio::test]
    async fn sends_a_file_with_its_infos_first_and_what_it_goes_with() {
        let setup = Setup::new(false, |_| None).await;
        // Bytes that hold line breaks and dashes, as a file does.
        let data = b"\r\n--x--\r\nmovie bytes".repeat(1000);
        let path = setup.file("Film été.mkv", &data);
        let target = UploadTarget {
            movie: Some("film".into()),
            tags: vec!["t1".into()],
            ..UploadTarget::library("photos")
        };
        setup.uploads.send_files(target, vec![path]);
        setup.ended(1).await;

        // Asked first whether the library has it.
        let exist = (setup.fake.requests().into_iter())
            .find(|r| r.path == "/libraries/photos/medias/exist")
            .expect("asked");
        assert_eq!(exist.query, [("hash".to_owned(), sha256(&data))]);

        let sent = setup.sent();
        assert_eq!(sent.len(), 1);
        let parts = parts(sent[0].body.as_ref().unwrap()).await;
        assert_eq!(parts.len(), 2);
        let (name, _, info) = &parts[0];
        assert_eq!(name, "info", "the server reads infos only before the file");
        let info: Value = serde_json::from_slice(info).unwrap();
        assert_eq!(info["name"], "Film été.mkv");
        assert_eq!(info["mimetype"], "video/x-matroska");
        assert_eq!(info["md5"], sha256(&data));
        assert_eq!(info["size"], data.len());
        assert_eq!(info["movie"], "film");
        assert_eq!(info["addTags"], json!([{"id": "t1"}]));
        assert!(info["created"].as_i64().unwrap() > 0);
        assert_eq!(
            info["kind"],
            Value::Null,
            "the server reads the kind of a plain file"
        );

        let (name, headers, bytes) = &parts[1];
        assert_eq!(name, "file");
        assert_eq!(bytes, &data);
        assert_eq!(header(headers, "filename"), Some("Film été.mkv"));
        assert_eq!(header(headers, "content-type"), Some("video/x-matroska"));
        // The server's progress reads the file's size from its part.
        assert_eq!(
            header(headers, "content-length"),
            Some(data.len().to_string().as_str())
        );

        let upload = &setup.uploads.list()[0];
        assert_eq!(upload.status, UploadStatus::Added);
        assert_eq!(upload.media.as_deref(), Some("added"));
        assert_eq!(
            upload.id, info["uploadId"],
            "followed in the server's events"
        );
        assert!(upload.sent_here);
        assert_eq!(upload.filename, "Film été.mkv");
        assert_eq!(upload.total, Some(data.len() as u64));
    }

    #[tokio::test]
    async fn a_file_the_library_has_is_not_sent() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/exist")
                .then(|| json!({"exist": true, "media": media("there", 1, json!({}))}))
        })
        .await;
        let path = setup.file("a.jpg", b"jpeg");
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        setup.ended(1).await;
        assert!(setup.sent().is_empty());
        let upload = &setup.uploads.list()[0];
        assert_eq!(upload.status, UploadStatus::Duplicate("there".into()));
        assert_eq!(upload.status_text, "Already in the library");
    }

    /// The title a file is added on, and what makes a media its file.
    fn titles() -> [(UploadTarget, Value); 3] {
        let library = UploadTarget::library("photos");
        let episode = FileEpisode {
            id: "show".into(),
            season: Some(1),
            episode: Some(2),
            episode_to: None,
        };
        [
            (
                UploadTarget {
                    movie: Some("film".into()),
                    ..library.clone()
                },
                json!({"movie": "film"}),
            ),
            (
                UploadTarget {
                    episode: Some(episode),
                    ..library.clone()
                },
                json!({"addSeries": [{"id": "show", "season": 1, "episode": 2}]}),
            ),
            (
                UploadTarget {
                    book: Some("tome".into()),
                    ..library
                },
                json!({"book": "tome"}),
            ),
        ]
    }

    /// The updates of the media `there` the server got, without what they leave alone.
    fn updates(setup: &Setup) -> Vec<Value> {
        (setup.fake.requests().into_iter())
            .filter(|r| r.method == Method::Patch && r.path == "/libraries/photos/medias")
            .map(|r| {
                let Some(Body::Json(body)) = r.body else {
                    panic!("a JSON body");
                };
                assert_eq!(body["ids"], json!(["there"]));
                let mut update = body["update"].clone();
                (update.as_object_mut().unwrap())
                    .retain(|_, value| !matches!(value, Value::Null | Value::Bool(false)));
                update
            })
            .collect()
    }

    #[tokio::test]
    async fn a_new_file_goes_with_its_title() {
        for (target, expected) in titles() {
            // As the server keeps it once added.
            let relations = match expected.get("book") {
                Some(book) => json!({"books": [book]}),
                None => match expected.get("movie") {
                    Some(movie) => json!({"movies": [movie]}),
                    None => json!({"series": expected["addSeries"]}),
                },
            };
            let setup = Setup::new(false, move |request| {
                (request.path == "/libraries/photos/medias/added/metadata")
                    .then(|| media("added", 1, relations.clone()))
            })
            .await;
            let path = setup.file("a.epub", b"file");
            setup.uploads.send_files(target, vec![path]);
            setup.ended(1).await;
            let info = &sent_infos(&setup).await[0];
            for (field, value) in expected.as_object().unwrap() {
                assert_eq!(&info[field], value, "{expected}");
            }
            assert!(updates(&setup).is_empty(), "nothing more to link");
        }
    }

    #[tokio::test]
    async fn a_file_the_library_has_joins_the_title_when_it_is_of_none() {
        // What the server says of it with its hash; `None`: nothing of its relations, which
        // are asked then. An album is not a title.
        let answers = [
            Some(json!({"tags": [{"id": "t1"}]})),
            Some(json!({"series": [{"id": "album"}]})),
            None,
        ];
        for relations in answers {
            for (target, expected) in titles() {
                let mut there = media("there", 1, json!({}));
                match &relations {
                    Some(relations) => there["relations"] = relations.clone(),
                    None => drop(there.as_object_mut().unwrap().remove("relations")),
                }
                let setup = Setup::new(false, move |request| match request.path.as_str() {
                    "/libraries/photos/medias/exist" => {
                        Some(json!({"exist": true, "media": there}))
                    }
                    "/libraries/photos/medias/there/metadata" => Some(media("there", 1, json!({}))),
                    _ => None,
                })
                .await;
                let path = setup.file("a.epub", b"file");
                (setup.uploads).send_files(target.clone(), vec![path.clone()]);
                setup.ended(1).await;
                let there = UploadStatus::Duplicate("there".into());
                assert_eq!(setup.uploads.list()[0].status, there);
                until("linked", async || updates(&setup).len() == 1).await;
                assert_eq!(updates(&setup), [expected]);
                assert!(setup.sent().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn a_file_the_library_has_stays_with_its_own_title() {
        let own = [
            json!({"movies": ["other"]}),
            json!({"books": ["other"]}),
            json!({"series": [{"id": "other", "season": 1, "episode": 1}]}),
        ];
        for relations in own {
            for (target, _) in titles() {
                let relations = relations.clone();
                let setup = Setup::new(false, move |request| {
                    (request.path == "/libraries/photos/medias/exist").then(
                        || json!({"exist": true, "media": media("there", 1, relations.clone())}),
                    )
                })
                .await;
                let path = setup.file("a.epub", b"file");
                setup.uploads.send_files(target, vec![path]);
                setup.ended(1).await;
                let there = UploadStatus::Duplicate("there".into());
                assert_eq!(setup.uploads.list()[0].status, there);
                assert!(setup.copy.actions(None).is_empty());
                assert!(updates(&setup).is_empty());
            }
        }
    }

    #[tokio::test]
    async fn a_link_still_to_send_counts_as_a_title() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/exist")
                .then(|| json!({"exist": true, "media": media("there", 1, json!({}))}))
        })
        .await;
        // The server takes no change for now: the first link waits.
        let held = setup.fake.gate.lock().await;
        *setup.fake.held.lock().unwrap() = Some("/libraries/photos/medias".into());
        let path = setup.file("a.epub", b"file");
        let [(film, _), _, (book, _)] = titles();
        (setup.uploads).send_files(book, vec![path.clone()]);
        setup.ended(1).await;
        assert_eq!(setup.copy.actions(Some("photos")).len(), 1);
        setup.uploads.send_files(film, vec![path]);
        setup.ended(2).await;
        assert_eq!(setup.copy.actions(Some("photos")).len(), 1);
        drop(held);
        until("sent", async || setup.copy.actions(None).is_empty()).await;
        assert_eq!(updates(&setup), [json!({"book": "tome"})]);
    }

    #[tokio::test]
    async fn a_link_to_a_file_goes_with_its_book() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": ["m-new"]}))
        })
        .await;
        let [_, _, (book, _)] = titles();
        setup.uploads.add_link(book, "https://site.example/a.epub");
        until("asked", async || setup.uploads.list()[0].media.is_some()).await;
        let sent = (setup.fake.requests().into_iter())
            .find(|r| r.path == "/libraries/photos/medias/download")
            .unwrap();
        let Some(Body::Json(sent)) = sent.body else {
            panic!("a JSON body");
        };
        assert_eq!(sent["requests"][0]["book"], json!({"id": "tome"}));
    }

    #[tokio::test]
    async fn a_folder_sends_its_files_but_what_cameras_leave_beside_them() {
        let setup = Setup::new(false, |_| None).await;
        setup.file("trip/b.jpg", b"b");
        setup.file("trip/a.jpg", b"a");
        setup.file("trip/a.jpg.json", b"{}");
        setup.file("trip/.DS_Store", b"x");
        setup.file("trip/day 2/c.mov", b"c");
        let episode = FileEpisode {
            id: "show".into(),
            season: Some(1),
            episode: Some(2),
            episode_to: None,
        };
        let target = UploadTarget {
            episode: Some(episode),
            ..UploadTarget::library("photos")
        };
        setup
            .uploads
            .send_files(target, vec![setup.files.0.join("trip")]);
        setup.ended(3).await;
        let names: Vec<String> = (setup.uploads.list().iter())
            .map(|u| u.filename.clone())
            .collect();
        assert_eq!(names, ["a.jpg", "b.jpg", "c.mov"]);
        let sent = setup.sent();
        assert_eq!(sent.len(), 3);
        let info: Value =
            serde_json::from_slice(&parts(sent[0].body.as_ref().unwrap()).await[0].2).unwrap();
        assert_eq!(
            info["addSeries"],
            json!([{"id": "show", "season": 1, "episode": 2}])
        );
    }

    #[tokio::test]
    async fn a_link_is_downloaded_by_the_server_and_its_file_chosen_here() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": ["m-new"]}))
        })
        .await;
        let target = UploadTarget {
            people: vec!["alice".into()],
            ..UploadTarget::library("photos")
        };
        setup
            .uploads
            .add_link(target, " https://site.example/post/9 ");
        until("asked", async || setup.uploads.list()[0].media.is_some()).await;
        let downloads = |setup: &Setup| -> Vec<Value> {
            (setup.fake.requests().into_iter())
                .filter(|r| r.path == "/libraries/photos/medias/download")
                .map(|r| {
                    assert_eq!(r.query, [("spawn".to_owned(), "true".to_owned())]);
                    match r.body {
                        Some(Body::Json(body)) => body,
                        _ => panic!("a JSON body"),
                    }
                })
                .collect()
        };
        let sent = downloads(&setup);
        assert_eq!(sent.len(), 1);
        let request = &sent[0]["requests"][0];
        assert_eq!(request["url"], "https://site.example/post/9");
        assert_eq!(request["people"], json!(["alice"]));
        let id = request["uploadId"].as_str().unwrap().to_owned();
        let upload = setup.uploads.list()[0].clone();
        assert_eq!(upload.id, id);
        assert_eq!(upload.filename, "9");
        assert_eq!(upload.status, UploadStatus::Downloading);
        assert_eq!(upload.media.as_deref(), Some("m-new"));

        // The post holds two files: the server asks which.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": {"needFileSelection": {
                "url": "", "files": [
                    {"name": "one.mp4", "size": 10}, {"name": "two.mp4", "size": 20}
                ]
            }}}}),
        );
        until("asked", async || {
            setup.uploads.list()[0].status == UploadStatus::ChooseFile
        })
        .await;
        assert_eq!(setup.uploads.list()[0].files, ["one.mp4", "two.mp4"]);

        // One chosen: the server's request again, as the same add.
        setup.uploads.choose_file(&id, Some("two.mp4"));
        until("chosen", async || downloads(&setup).len() == 2).await;
        let request = &downloads(&setup)[1]["requests"][0];
        // The link as added, with what it goes with: the event holds neither.
        assert_eq!(request["url"], "https://site.example/post/9");
        assert_eq!(request["people"], json!(["alice"]));
        assert_eq!(request["files"], Value::Null);
        assert_eq!(request["selectedFile"], "two.mp4");
        assert_eq!(request["uploadId"], id.as_str());
        let upload = setup.uploads.list()[0].clone();
        assert_eq!(upload.status, UploadStatus::Downloading);
        assert_eq!(upload.filename, "two.mp4");
        assert!(upload.files.is_empty());
    }

    #[tokio::test]
    async fn an_album_of_a_page_is_one_add() {
        use crate::app::page_capture::{BrowserState, PageCapture, PageInfo, PageParsers, Pick};

        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": ["album"]}))
        })
        .await;
        let mut capture = PageCapture::new(PageParsers::default());
        capture.opened("https://site.example/post/9");
        let urls = ["a", "b"].map(|name| format!("https://cdn.example/{name}.jpg"));
        for url in &urls {
            let told = json!({"redseat": "media", "url": url, "tag": "image"});
            assert!(capture.message(&told.to_string()));
        }
        let target = UploadTarget {
            people: vec!["alice".into()],
            ..UploadTarget::library("photos")
        };
        let info = PageInfo {
            title: Some("A post".into()),
            season: Some(3),
            ..Default::default()
        };
        let pick = Pick::Medias {
            urls: urls.to_vec(),
            album: true,
        };
        let browser = BrowserState::default();
        capture.add(&setup.uploads, target, &pick, &info, &browser, false);
        until("asked", async || setup.uploads.list()[0].media.is_some()).await;
        let list = setup.uploads.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].filename, "A post");
        let upload = Some(list[0].id.clone());
        assert!(capture.medias().iter().all(|media| media.upload == upload));

        let asked = (setup.fake.requests().into_iter())
            .find(|r| r.path == "/libraries/photos/medias/download")
            .unwrap();
        let Some(Body::Json(body)) = asked.body else {
            panic!("a JSON body");
        };
        assert_eq!(body["group"], true);
        assert_eq!(body["groupFilename"], "A post");
        // Followed by its first request: a library without albums adds the others apart.
        assert_eq!(body["requests"][0]["uploadId"], list[0].id.as_str());
        assert_eq!(body["requests"][1]["uploadId"], json!(null));
        let requests = body["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 2);
        for (request, url) in requests.iter().zip(&urls) {
            assert_eq!(request["url"], url.as_str());
            assert_eq!(request["people"], json!(["alice"]));
            // The page's, kept without an episode added on.
            assert_eq!(request["season"], 3);
        }

        // Its events move it on, under its own name.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {
                "id": list[0].id, "type": "finished", "filename": "x1.zip", "media": "album"
            }}),
        );
        setup.ended(1).await;
        let upload = setup.uploads.list()[0].clone();
        assert_eq!(upload.status, UploadStatus::Added);
        assert_eq!(upload.filename, "A post");
    }

    #[tokio::test]
    async fn what_a_browser_s_panel_adds_is_followed_by_it() {
        use crate::app::page_capture::panel::{AddStand, PagePanel};
        use crate::app::page_capture::{BrowserState, PageParsers, Pick};

        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": ["m"]}))
        })
        .await;
        let target = || UploadTarget::library("photos");
        // Not the browser's.
        setup.uploads.add_link(target(), "https://other.example/x");
        let mut panel = PagePanel::new(PageParsers::default());
        panel.opened("https://site.example/post/9");
        let url = "https://cdn.example/a.jpg";
        let told = json!({"redseat": "media", "url": url, "tag": "image"});
        panel.told(&told.to_string());
        panel.set_title(" Mine ");
        panel.pick(url);
        let browser = BrowserState::default();
        panel.send(&setup.uploads, target(), &panel.picked(false), &browser);
        panel.send(&setup.uploads, target(), &Pick::Page, &browser);
        let asked = || -> Vec<Value> {
            (setup.fake.requests().into_iter())
                .filter(|r| r.path == "/libraries/photos/medias/download")
                .filter_map(|r| match r.body {
                    Some(Body::Json(body)) => Some(body["requests"][0].clone()),
                    _ => None,
                })
                .collect()
        };
        until("asked", async || asked().len() == 3).await;
        let of = |url: &str| (asked().into_iter()).find(|r| r["url"] == url).unwrap();
        assert_eq!(of(url)["title"], "Mine");
        assert_eq!(of(url)["ignoreOriginDuplicate"], false);
        assert_eq!(of("https://site.example/post/9")["title"], "Mine");
        let view = panel.view(&setup.uploads.list());
        assert_eq!(view.add_picked, None, "nothing is left chosen");
        assert_eq!(view.summary.as_deref(), Some("Adding 2"));
        assert!(view.page.expect("the page's add").going);
        let mark = view.sections[0].files[0].mark.clone().unwrap();
        assert_eq!(mark.stand, AddStand::Adding);

        // The library had it: asked again, it is another file of this page.
        let id = of(url)["uploadId"].as_str().unwrap().to_owned();
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": {"duplicate": "m0"}}}),
        );
        let there = || panel.view(&setup.uploads.list()).summary;
        until("there", async || {
            there().as_deref() == Some("Adding 1 · 1 already in the library")
        })
        .await;
        panel.pick(url);
        panel.send(&setup.uploads, target(), &panel.picked(false), &browser);
        until("asked again", async || asked().len() == 4).await;
        assert_eq!(asked()[3]["ignoreOriginDuplicate"], true);
    }

    #[tokio::test]
    async fn all_the_files_of_a_link_are_each_their_own_add() {
        use crate::app::page_capture::panel::{AddStand, PagePanel};
        use crate::app::page_capture::{BrowserState, PageParsers, Pick};

        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": []}))
        })
        .await;
        let mut panel = PagePanel::new(PageParsers::default());
        panel.opened("https://site.example/post/9");
        let (target, browser) = (UploadTarget::library("photos"), BrowserState::default());
        panel.send(&setup.uploads, target, &Pick::Page, &browser);
        until("listed", async || !setup.uploads.list().is_empty()).await;
        let id = setup.uploads.list()[0].id.clone();
        until("sent", async || {
            setup
                .fake
                .requests()
                .iter()
                .any(|r| r.path.ends_with("/medias/download"))
        })
        .await;
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": {"needFileSelection": {
                "url": "", "files": [
                    {"name": "one.mp4", "size": 10}, {"name": "two.mp4", "size": 20}
                ]
            }}}}),
        );
        until("asked", async || {
            setup.uploads.list()[0].status == UploadStatus::ChooseFile
        })
        .await;
        assert_eq!(panel.choose_file(&setup.uploads, &id, None).len(), 2);
        until("both sent", async || {
            (setup.fake.requests().iter())
                .filter(|r| r.path.ends_with("/medias/download"))
                .count()
                == 3
        })
        .await;
        let list = setup.uploads.list();
        let names: Vec<&str> = list.iter().map(|u| u.filename.as_str()).collect();
        assert_eq!(names, ["one.mp4", "two.mp4"]);
        assert!(list.iter().all(|u| u.id != id && u.sent_here));
        // The page they come from still says where they stand.
        let view = panel.view(&list);
        assert!(view.page.as_ref().is_some_and(|page| page.going));
        let ended = [UploadStatus::Added, UploadStatus::Failed("no".into())];
        let ended: Vec<crate::app::uploads::Upload> = (list.into_iter().zip(ended))
            .map(|(upload, status)| crate::app::uploads::Upload { status, ..upload })
            .collect();
        let page = panel.view(&ended).page.unwrap();
        assert!(!page.going);
        assert_eq!(page.mark, Some(AddStand::Failed.into()));
    }

    #[tokio::test]
    async fn a_late_event_does_not_take_back_a_file_sent() {
        let setup = Setup::new(false, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        setup.ended(1).await;
        let id = setup.uploads.list()[0].id.clone();
        setup.fake.send_event(
        "upload_progress",
        "uploadProgress",
        json!({"library": "photos", "progress": {"id": id, "type": "transfert", "current": 1, "total": 4}}),
    );
        // A later event of another upload shows the first was heard.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": "other", "type": "download"}}),
        );
        until("heard", async || setup.uploads.list().len() == 2).await;
        assert_eq!(setup.uploads.list()[0].status, UploadStatus::Added);
    }

    #[tokio::test]
    async fn a_canceled_file_is_taken_out() {
        let setup = Setup::new(false, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        // The server holds its requests: the file waits for its hash to be checked.
        let held = setup.fake.gate.lock().await;
        *setup.fake.gated.lock().unwrap() = Some("photos".into());
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        until("asked", async || {
            !setup.fake.waited.lock().unwrap().is_empty()
        })
        .await;
        let upload = setup.uploads.list()[0].clone();
        assert_eq!(upload.status, UploadStatus::Preparing);
        setup.uploads.cancel(&upload.id);
        assert!(setup.uploads.list().is_empty());
        drop(held);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(setup.sent().is_empty());
        assert!(setup.uploads.list().is_empty());
    }

    /// A reader of videos that gives the same video for every file.
    struct FakeReader(VideoInfo, Mutex<Vec<PathBuf>>);

    impl VideoReader for FakeReader {
        fn read(&self, path: &Path) -> Option<VideoInfo> {
            self.1.lock().unwrap().push(path.to_owned());
            Some(self.0.clone())
        }
    }

    /// A `width × height` PNG.
    #[cfg(feature = "photos")]
    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([200, 30, 30]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[cfg(feature = "photos")]
    #[tokio::test]
    async fn an_encrypted_library_gets_what_its_server_cannot_read() {
        use crate::crypto::{decrypt_file_bytes, decrypt_text, derive_key, derive_text_key};

        let setup = Setup::new(true, |_| None).await;
        setup
            .copy
            .mirror()
            .set_passphrase("photos", "secret")
            .await
            .unwrap();
        let frame = png(1920, 1080);
        let reader = Arc::new(FakeReader(
            VideoInfo {
                duration: Some(6.4),
                width: Some(1920),
                height: Some(1080),
                frame: Some(frame),
            },
            Mutex::default(),
        ));
        setup.uploads.set_video_reader(reader.clone());
        let photo = png(1200, 800);
        let photo_path = setup.file("IMG_1.png", &photo);
        let video = b"not really a video".repeat(100);
        let video_path = setup.file("clip.mp4", &video);
        setup.uploads.send_files(
            UploadTarget::library("photos"),
            vec![photo_path, video_path.clone()],
        );
        setup.ended(2).await;
        assert_eq!(*reader.1.lock().unwrap(), [video_path]);

        let key = derive_key("secret");
        let text_key = derive_text_key("secret");
        let sent = setup.sent();
        assert_eq!(sent.len(), 2);
        let mut infos = Vec::new();
        for request in &sent {
            let parts = parts(request.body.as_ref().unwrap()).await;
            let info: Value = serde_json::from_slice(&parts[0].2).unwrap();
            let (_, headers, file) = &parts[1];
            // The names go encrypted, with the text key.
            let encrypted_name = info["name"].as_str().unwrap();
            let name = decrypt_text(&text_key, encrypted_name).unwrap();
            let (data, mime) = match name.as_str() {
                "IMG_1.png" => (&photo, "image/png"),
                "clip.mp4" => (&video, "video/mp4"),
                other => panic!("sent {other}"),
            };
            assert_ne!(encrypted_name, name);
            assert_eq!(header(headers, "filename"), Some(encrypted_name));
            // The server's events name it as sent: the list keeps its own name.
            let id = info["uploadId"].as_str().unwrap();
            setup.fake.send_event(
                "upload_progress",
                "uploadProgress",
                json!({"library": "photos", "progress": {"id": id, "type": "finished",
                "filename": encrypted_name}}),
            );
            assert_eq!(info["mimetype"], mime);
            assert_eq!(header(headers, "content-type"), Some(mime));
            // The hash of the file as added, to find it again.
            assert_eq!(info["md5"], sha256(data));
            // Its encrypted data's size, and no length on the part: the server would keep
            // that one, the header and thumbnail with it.
            assert_eq!(
                info["size"],
                crate::crypto::cbc_encrypted_size(data.len() as u64)
            );
            assert_eq!(header(headers, "content-length"), None);
            assert!(info["iv"].as_str().is_some());

            let decrypted = decrypt_file_bytes(&key, file).unwrap();
            assert_eq!(&decrypted.data, data);
            let thumb = decrypted.thumb.expect("a thumbnail");
            assert_eq!(
                info["thumbsize"],
                crate::crypto::cbc_encrypted_size(thumb.len() as u64)
            );
            let thumb = image::load_from_memory(&thumb).unwrap();
            assert_eq!(thumb.width().max(thumb.height()), super::super::THUMB_SIDE);
            infos.push(info);
        }
        infos.sort_by_key(|info| info["kind"].as_str().unwrap().to_owned());
        // An event of another upload shows the ones before were heard.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": "other", "type": "download"}}),
        );
        until("heard", async || setup.uploads.list().len() == 3).await;
        let mut names: Vec<String> = (setup.uploads.list().iter().take(2))
            .map(|u| u.filename.clone())
            .collect();
        names.sort();
        assert_eq!(names, ["IMG_1.png", "clip.mp4"]);
        assert!(
            setup
                .uploads
                .list()
                .iter()
                .take(2)
                .all(|u| u.media.as_deref() == Some("added"))
        );
        assert_eq!(infos[0]["kind"], "photo");
        assert_eq!(
            (infos[0]["width"].clone(), infos[0]["height"].clone()),
            (json!(1200), json!(800))
        );
        assert_eq!(infos[0]["duration"], Value::Null);
        assert_eq!(infos[1]["kind"], "video");
        assert_eq!(
            (infos[1]["width"].clone(), infos[1]["height"].clone()),
            (json!(1920), json!(1080))
        );
        // Whole seconds, never milliseconds.
        assert_eq!(infos[1]["duration"], 6);
    }

    /// All a phone knows of a photo it sends.
    fn phone_infos() -> FileInfos {
        FileInfos {
            created: Some(1_600_000_000_000),
            modified: Some(1_600_000_100_000),
            lat: Some(48.85),
            long: Some(-2.35),
            origin: Some(RsLink {
                platform: "ios".into(),
                id: "A1/L0/001".into(),
                file: Some("IMG_1.HEIC".into()),
                ..Default::default()
            }),
            width: Some(4000),
            height: Some(3000),
            duration: Some(7),
            orientation: Some(6),
            model: Some("Maker Phone 9".into()),
            focal: Some(26),
            iso: Some(80),
            f_number: Some(1.8),
            sspeed: Some("1/250".into()),
            color_space: Some("RGB".into()),
            icc: Some("Display P3".into()),
        }
    }

    /// The infos of the files sent, in order.
    async fn sent_infos(setup: &Setup) -> Vec<Value> {
        let mut infos = Vec::new();
        for request in setup.sent() {
            let parts = parts(request.body.as_ref().unwrap()).await;
            infos.push(serde_json::from_slice(&parts[0].2).unwrap());
        }
        infos
    }

    const ENCRYPTED_ONLY: [&str; 12] = [
        "width",
        "height",
        "mp",
        "duration",
        "orientation",
        "model",
        "focal",
        "iso",
        "fNumber",
        "sspeed",
        "colorSpace",
        "icc",
    ];

    #[tokio::test]
    async fn a_file_goes_with_what_the_server_cannot_read_of_it() {
        let setup = Setup::new(false, |_| None).await;
        // The exported copy has a temporary name, and is dated today.
        let path = setup.file("export-83.tmp", b"heic bytes");
        let file = SentFile {
            name: Some("IMG_1.HEIC".into()),
            mimetype: Some("image/heic".into()),
            infos: phone_infos(),
            ..SentFile::new(path)
        };
        (setup.uploads).send_with(UploadTarget::library("photos"), vec![file]);
        setup.ended(1).await;
        assert_eq!(setup.uploads.list()[0].filename, "IMG_1.HEIC");
        let info = &sent_infos(&setup).await[0];
        assert_eq!(info["name"], "IMG_1.HEIC");
        assert_eq!(info["mimetype"], "image/heic");
        assert_eq!(info["created"], 1_600_000_000_000i64);
        assert_eq!(info["modified"], 1_600_000_100_000i64);
        assert_eq!(
            (&info["lat"], &info["long"]),
            (&json!(48.85), &json!(-2.35))
        );
        assert_eq!(info["origin"]["platform"], "ios");
        assert_eq!(info["origin"]["id"], "A1/L0/001");
        assert_eq!(info["origin"]["file"], "IMG_1.HEIC");
        for field in ENCRYPTED_ONLY {
            assert_eq!(info[field], Value::Null, "{field}: the server reads it");
        }
    }

    #[tokio::test]
    async fn a_position_not_given_is_not_made_up() {
        let setup = Setup::new(false, |_| None).await;
        let half = SentFile {
            infos: FileInfos {
                lat: Some(48.85),
                created: Some(5_000),
                ..Default::default()
            },
            ..SentFile::new(setup.file("a.jpg", b"a"))
        };
        (setup.uploads).send_with(UploadTarget::library("photos"), vec![half]);
        setup.ended(1).await;
        let info = &sent_infos(&setup).await[0];
        assert_eq!((&info["lat"], &info["long"]), (&Value::Null, &Value::Null));
        assert_eq!(info["origin"], Value::Null);
        // The date given wins, the other one is the file's.
        assert_eq!(info["created"], 5_000);
        assert!(info["modified"].as_i64().unwrap() > 1_600_000_000_000);
    }

    #[tokio::test]
    async fn an_encrypted_library_gets_all_the_app_knows() {
        let setup = Setup::new(true, |_| None).await;
        (setup.copy.mirror().set_passphrase("photos", "secret"))
            .await
            .unwrap();
        // The reader says otherwise: what the app gives wins.
        let reader = VideoInfo {
            duration: Some(90.0),
            width: Some(10),
            height: Some(20),
            frame: None,
        };
        (setup.uploads).set_video_reader(Arc::new(FakeReader(reader, Mutex::default())));
        let given = SentFile {
            name: Some("IMG_1.MOV".into()),
            infos: phone_infos(),
            ..SentFile::new(setup.file("export.tmp", b"mov bytes"))
        };
        // Half a size is none: both sides are read here.
        let read = SentFile {
            name: Some("IMG_2.MOV".into()),
            infos: FileInfos {
                width: Some(4000),
                ..Default::default()
            },
            ..SentFile::new(setup.file("export-2.tmp", b"other mov bytes"))
        };
        (setup.uploads).send_with(UploadTarget::library("photos"), vec![given]);
        setup.ended(1).await;
        (setup.uploads).send_with(UploadTarget::library("photos"), vec![read]);
        setup.ended(2).await;
        let infos = sent_infos(&setup).await;
        let info = &infos[0];
        assert_eq!(info["kind"], "video");
        assert_eq!(info["created"], 1_600_000_000_000i64);
        assert_eq!(
            (&info["lat"], &info["long"]),
            (&json!(48.85), &json!(-2.35))
        );
        assert_eq!(info["origin"]["id"], "A1/L0/001");
        let sent: Vec<&Value> = ENCRYPTED_ONLY.iter().map(|field| &info[field]).collect();
        let expected = json!([
            4000,
            3000,
            12,
            7,
            6,
            "Maker Phone 9",
            26,
            80,
            1.8,
            "1/250",
            "RGB",
            "Display P3"
        ]);
        assert_eq!(json!(sent), expected);
        let info = &infos[1];
        assert_eq!((&info["width"], &info["height"]), (&json!(10), &json!(20)));
        assert_eq!(info["duration"], 90);
        assert_eq!(info["model"], Value::Null);
    }

    #[tokio::test]
    async fn a_file_refused_as_a_duplicate_names_the_media_there() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/there/metadata")
                .then(|| media("there", 1, json!({})))
        })
        .await;
        let served = setup.fake.plugins.lock().unwrap().clone().unwrap();
        *setup.fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            if request.method == Method::Post && request.path == "/libraries/photos/medias" {
                let body = br#"{"error":{"value":{"type":"DUPLICATE","id":"there","element":{}}}}"#;
                return Some(Err(Error::from_status(409, Some(&request.path), body)));
            }
            served(request)
        }));
        let path = setup.file("a.jpg", b"jpeg");
        let [_, _, (book, _)] = titles();
        setup.uploads.send_files(book, vec![path]);
        setup.ended(1).await;
        let upload = &setup.uploads.list()[0];
        assert_eq!(upload.status, UploadStatus::Duplicate("there".into()));
        assert_eq!(upload.media.as_deref(), Some("there"));
        // Of no title yet: a file of the book.
        until("linked", async || !updates(&setup).is_empty()).await;
        assert_eq!(updates(&setup), [json!({"book": "tome"})]);
    }

    #[tokio::test]
    async fn a_file_another_device_added_meanwhile_joins_the_title() {
        // The server answers the media there, not a duplicate.
        let setup = Setup::new(false, |request| match request.path.as_str() {
            "/libraries/photos/medias" if request.method == Method::Post => {
                Some(media("there", 1, json!({})))
            }
            "/libraries/photos/medias/there/metadata" => Some(media("there", 1, json!({}))),
            _ => None,
        })
        .await;
        let path = setup.file("a.jpg", b"jpeg");
        let [_, _, (book, _)] = titles();
        // What it is of could not be read: the add fails, to be made again.
        let served = setup.fake.plugins.lock().unwrap().clone().unwrap();
        let failed = AtomicBool::new(false);
        *setup.fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            if request.path.ends_with("/there/metadata") && !failed.swap(true, Ordering::SeqCst) {
                return Some(Err(Error::from_status(503, Some(&request.path), b"")));
            }
            served(request)
        }));
        (setup.uploads).send_files(book.clone(), vec![path.clone()]);
        setup.ended(1).await;
        let status = &setup.uploads.list()[0].status;
        assert!(matches!(status, UploadStatus::Failed(_)), "{status:?}");
        assert!(updates(&setup).is_empty());
        setup.uploads.send_files(book, vec![path]);
        until("linked", async || !updates(&setup).is_empty()).await;
        assert_eq!(updates(&setup), [json!({"book": "tome"})]);
    }

    /// With a keyring, the server learns neither the name, the type, nor the hash.
    #[cfg(feature = "photos")]
    #[tokio::test]
    async fn a_library_with_a_keyring_gets_files_it_says_nothing_of() {
        use crate::test_support::vault::Vault;
        use crate::types::media::MediaFileQuery;

        let setup = Setup::new(true, |_| None).await;
        let vault = Vault::empty("photos");
        vault.serve(&setup.fake);
        let mirror = setup.copy.mirror();
        mirror.create_keyring("photos", "new words").await.unwrap();
        let photo = png(1200, 800);
        let path = setup.file("IMG_1.png", &photo);
        let target = UploadTarget::library("photos");
        setup.uploads.send_files(target.clone(), vec![path.clone()]);
        setup.ended(1).await;
        let [request] = &setup.sent()[..] else {
            panic!("one file sent");
        };
        let parts = parts(request.body.as_ref().unwrap()).await;
        let names: Vec<&str> = parts.iter().map(|(name, ..)| name.as_str()).collect();
        assert_eq!(names, ["info", "thumb", "file"]);
        let clear: Value = serde_json::from_slice(&parts[0].2).unwrap();
        assert_eq!(
            (&clear["width"], &clear["height"]),
            (&json!(1200), &json!(800))
        );
        for (_, headers, data) in &parts {
            let all = format!("{headers:?}{}", String::from_utf8_lossy(data));
            for secret in ["IMG_1", "image/png", &sha256(&photo)] {
                assert!(!all.contains(secret), "{secret}");
            }
        }
        let sent = setup.uploads.list().remove(0);
        assert_eq!(sent.filename, "IMG_1.png");
        assert_eq!(sent.status, UploadStatus::Added, "{sent:?}");

        // Read back.
        let stored = serde_json::from_value(vault.state().medias[0].clone()).unwrap();
        let media: crate::types::media::Media = setup.copy.reveal("photos", stored);
        assert_eq!(
            (media.name.as_str(), media.mimetype.as_str()),
            ("IMG_1.png", "image/png")
        );
        assert_eq!(media.size, Some(photo.len() as u64));
        let api = mirror.library_api("photos").unwrap();
        let read = api.get_media(&media, &MediaFileQuery::default()).await;
        assert_eq!(read.unwrap(), photo);
        let thumb = image::load_from_memory(&api.get_thumb(&media).await.unwrap()).unwrap();
        assert_eq!(thumb.width().max(thumb.height()), super::super::THUMB_SIDE);

        // There already: not sent again.
        setup.uploads.send_files(target, vec![path]);
        setup.ended(2).await;
        assert_eq!(setup.sent().len(), 1);
    }

    #[tokio::test]
    async fn an_encrypted_library_locked_sends_nothing() {
        let setup = Setup::new(true, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        setup.ended(1).await;
        assert!(setup.sent().is_empty());
        assert!(matches!(
            setup.uploads.list()[0].status,
            UploadStatus::Failed(_)
        ));
    }

    #[tokio::test]
    async fn an_answer_names_the_media_an_earlier_event_did_not() {
        let setup = Setup::new(false, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        // The server holds the send's answer: its events come first.
        let held = setup.fake.gate.lock().await;
        *setup.fake.gated.lock().unwrap() = Some("photos".into());
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        until("asked", async || {
            !setup.fake.waited.lock().unwrap().is_empty()
        })
        .await;
        let id = setup.uploads.list()[0].id.clone();
        // An older server's event: added, no media named.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": "finished"}}),
        );
        until("added", async || {
            setup.uploads.list()[0].status == UploadStatus::Added
        })
        .await;
        assert_eq!(setup.uploads.list()[0].media, None);
        drop(held);
        until("named", async || setup.uploads.list()[0].media.is_some()).await;
        assert_eq!(setup.uploads.list()[0].media.as_deref(), Some("added"));
    }

    #[cfg(feature = "http")]
    #[tokio::test]
    async fn an_encrypted_library_gets_a_page_s_files_through_this_device() {
        use crate::app::page_capture::panel::PagePanel;
        use crate::app::page_capture::{BrowserState, PageParsers, Pick};
        use std::io::{Read as _, Write as _};

        // A site that has one picture, whose address doesn't say it is one.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut asked = [0; 4096];
                let read = stream.read(&mut asked).unwrap_or_default();
                let there = asked[..read].starts_with(b"GET /photo ");
                let status = if there { "200 OK" } else { "404 Not Found" };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\nConnection: close\r\n\r\njpeg"
                );
            }
        });
        let setup = Setup::new(true, |_| None).await;
        (setup.copy.mirror().set_passphrase("photos", "secret"))
            .await
            .unwrap();
        let mut panel = PagePanel::new(PageParsers::default());
        let folder = setup.files.0.join("fetched");
        panel.set_fetch(folder.clone());
        panel.opened(&format!("{site}/post"));
        for name in ["photo", "gone"] {
            let url = format!("{site}/{name}");
            panel.told(&json!({"redseat": "media", "url": url, "tag": "image"}).to_string());
        }
        panel.pick_all(crate::app::page_capture::FoundKind::Image, true);
        panel.set_title("At the sea");
        let (target, browser) = (UploadTarget::library("photos"), BrowserState::default());
        let pick = panel.picked(false);
        assert_eq!(
            panel
                .send(&setup.uploads, target.clone(), &pick, &browser)
                .len(),
            2
        );
        assert!(
            panel
                .send(&setup.uploads, target, &Pick::Page, &browser)
                .is_empty()
        );
        setup.ended(2).await;

        let list = setup.uploads.list();
        assert_eq!(list[0].status, UploadStatus::Added);
        let refused = UploadStatus::Failed("The site doesn’t give this file.".into());
        assert_eq!(list[1].status, refused);
        let view = panel.view(&list);
        assert_eq!(view.summary.as_deref(), Some("1 added · 1 not added"));
        assert_eq!(
            view.sections[0].files[0].mark.as_ref().unwrap().label,
            "Added"
        );
        let infos = sent_infos(&setup).await;
        assert_eq!((infos.len(), &infos[0]["kind"]), (1, &json!("photo")));
        assert_eq!(infos[0]["mimetype"], "image/jpeg");
        assert_eq!(list[0].filename, "At the sea");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
        let asked = (setup.fake.requests().iter()).any(|r| r.path.ends_with("/medias/download"));
        assert!(!asked, "its server writes nothing");
    }

    #[tokio::test]
    async fn an_encrypted_library_takes_no_link() {
        let setup = Setup::new(true, |_| None).await;
        setup.uploads.add_link(
            UploadTarget::library("photos"),
            "https://site.example/a.mp4",
        );
        until("failed", async || {
            matches!(setup.uploads.list()[0].status, UploadStatus::Failed(_))
        })
        .await;
        let asked = (setup.fake.requests().iter()).any(|r| r.path.ends_with("/medias/download"));
        assert!(!asked, "the server would refuse it without a word");
    }

    #[tokio::test]
    async fn a_late_event_does_not_list_a_canceled_file_again() {
        let setup = Setup::new(false, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        let held = setup.fake.gate.lock().await;
        *setup.fake.gated.lock().unwrap() = Some("photos".into());
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        until("asked", async || {
            !setup.fake.waited.lock().unwrap().is_empty()
        })
        .await;
        let id = setup.uploads.list()[0].id.clone();
        setup.uploads.cancel(&id);
        // The server's write was on its way.
        setup.fake.send_event(
        "upload_progress",
        "uploadProgress",
        json!({"library": "photos", "progress": {"id": id, "type": "transfert", "current": 1, "total": 4}}),
    );
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": "other", "type": "download"}}),
        );
        until("heard", async || !setup.uploads.list().is_empty()).await;
        let ids: Vec<String> = setup.uploads.list().iter().map(|u| u.id.clone()).collect();
        assert_eq!(ids, ["other"]);
        drop(held);
    }

    #[tokio::test]
    async fn a_late_finished_event_keeps_the_media_and_a_duplicate_moves_it() {
        let setup = Setup::new(false, |_| None).await;
        let path = setup.file("a.jpg", b"jpeg");
        setup
            .uploads
            .send_files(UploadTarget::library("photos"), vec![path]);
        setup.ended(1).await;
        let id = setup.uploads.list()[0].id.clone();
        // Ended after the answer, naming no media.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": "finished"}}),
        );
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": "other", "type": "download"}}),
        );
        until("heard", async || setup.uploads.list().len() == 2).await;
        assert_eq!(setup.uploads.list()[0].media.as_deref(), Some("added"));
        // The server found it was there already.
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": {"duplicate": "there"}}}),
        );
        until("duplicate", async || {
            setup.uploads.list()[0].status == UploadStatus::Duplicate("there".into())
        })
        .await;
        assert_eq!(setup.uploads.list()[0].media.as_deref(), Some("there"));
        assert_eq!(setup.uploads.list()[0].filename, "a.jpg");
    }

    #[tokio::test]
    async fn a_link_found_already_there_names_that_media() {
        let setup = Setup::new(false, |request| {
            (request.path == "/libraries/photos/medias/download")
                .then(|| json!({"downloading": true, "medias": ["m-new"]}))
        })
        .await;
        setup.uploads.add_link(
            UploadTarget::library("photos"),
            "https://site.example/post/9",
        );
        until("asked", async || {
            setup
                .uploads
                .list()
                .first()
                .is_some_and(|u| u.media.is_some())
        })
        .await;
        let id = setup.uploads.list()[0].id.clone();
        setup.fake.send_event(
            "upload_progress",
            "uploadProgress",
            json!({"library": "photos", "progress": {"id": id, "type": {"duplicate": "there"}}}),
        );
        until("duplicate", async || {
            setup.uploads.list()[0].status == UploadStatus::Duplicate("there".into())
        })
        .await;
        assert_eq!(setup.uploads.list()[0].media.as_deref(), Some("there"));
    }
}
