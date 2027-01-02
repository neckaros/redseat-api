//! Server-wide calls. Port of `@redseat/api` `server.ts`, for the calls the Redseat
//! apps use.

use std::time::Duration;

use crate::client::RedseatClient;
use crate::error::Result;
use crate::library::LibraryApi;
use crate::types::backup::{
    Backup, BackupForAdd, BackupForUpdate, BackupRestoreRequest, BackupWithStatus, RestoreStatus,
};
use crate::types::blocker::{Blocker, SiteSession};
use crate::types::credential::Credential;
use crate::types::gallery_dl::GalleryDlSite;
use crate::types::library::{ServerLibraryForAdd, ServerLibraryForRead};
use crate::types::plugin::{Plugin, PluginForInstall, PluginForUpdate};
use crate::types::server_tool::{ServerTool, ServerToolId};
use crate::types::watched::Watched;

/// Calls on a whole server.
#[derive(Debug, Clone)]
pub struct ServerApi {
    client: RedseatClient,
}

impl ServerApi {
    pub fn new(client: RedseatClient) -> Self {
        ServerApi { client }
    }

    pub fn client(&self) -> &RedseatClient {
        &self.client
    }

    /// The libraries the user can read, as the user sees them: the server leaves out
    /// `settings` and `root` for libraries the user does not administer.
    pub async fn get_libraries(&self) -> Result<Vec<ServerLibraryForRead>> {
        self.client.run(calls::get_libraries()).await
    }

    /// One library, as the user sees it.
    pub async fn get_library(&self, library: &str) -> Result<ServerLibraryForRead> {
        self.client.run(calls::get_library(library)).await
    }

    /// Creates a library and returns it. Needs the server's admin role.
    pub async fn add_library(&self, library: &ServerLibraryForAdd) -> Result<ServerLibraryForRead> {
        self.client.run(calls::add_library(library)?).await
    }

    /// Checks that the server answers, within `timeout` when given (else the
    /// transport's own).
    pub async fn ping(&self, timeout: Option<Duration>) -> Result<()> {
        self.client.run(calls::ping(timeout)).await
    }

    /// What the user watched or read, on all the libraries of the server: one entry
    /// per movie, episode or book, with its date. An entry's `id` is a history id
    /// (`movie:imdb/tt0078748`, `episode:imdb/tt0903747/1/2`...), not the id of an
    /// item of a library.
    pub async fn get_history(&self) -> Result<Vec<Watched>> {
        self.client.run(calls::get_history()).await
    }

    /// Hides `library` from the user's library lists (`hidden`), or shows it again: a
    /// preference of the user, kept by the server. The library, and what its other
    /// users see, do not change; [`ServerLibraryForRead::hidden`] says it in later
    /// lists.
    pub async fn set_library_hidden(&self, library: &str, hidden: bool) -> Result<()> {
        self.client
            .run(calls::set_library_hidden(library, hidden))
            .await
    }

    // --- Backups (the server's admins)

    /// The backups, each with the status of its last or current run.
    pub async fn get_backups(&self) -> Result<Vec<BackupWithStatus>> {
        self.client.run(calls::get_backups()).await
    }

    /// Creates a backup and returns it. Its schedule starts at once.
    pub async fn add_backup(&self, backup: &BackupForAdd) -> Result<Backup> {
        self.client.run(calls::add_backup(backup)?).await
    }

    /// Changes a backup and returns it.
    pub async fn update_backup(&self, backup: &str, update: &BackupForUpdate) -> Result<Backup> {
        self.client.run(calls::update_backup(backup, update)?).await
    }

    /// Deletes a backup's settings. The files it stored stay where they are.
    pub async fn remove_backup(&self, backup: &str) -> Result<()> {
        self.client.run(calls::remove_backup(backup)).await
    }

    /// Runs a backup now. The `backups` events tell how it goes.
    pub async fn start_backup(&self, backup: &str) -> Result<()> {
        self.client.run(calls::start_backup(backup)).await
    }

    /// Restores the backup at a place this server doesn't know: the whole server on one
    /// without libraries, which then starts again, or a library, added to be restored
    /// with [`LibraryApi::restore`]. Answers at once: the `restores` events tell how it
    /// goes.
    pub async fn restore_backup(&self, request: &BackupRestoreRequest) -> Result<RestoreStatus> {
        self.client.run(calls::restore_backup(request)?).await
    }

    /// The restores made since the server started, of backups and of libraries.
    pub async fn get_restores(&self) -> Result<Vec<RestoreStatus>> {
        self.client.run(calls::get_restores()).await
    }

    // --- Tools (the server's admins)

    /// The programs the server downloads and runs, with their versions.
    pub async fn get_tools(&self) -> Result<Vec<ServerTool>> {
        self.client.run(calls::get_tools()).await
    }

    /// Starts the update of a program to its newest version and returns it, updating.
    /// The update goes on in the background: [`Self::get_tools`] says when it ends.
    pub async fn update_tool(&self, tool: ServerToolId) -> Result<ServerTool> {
        self.client.run(calls::update_tool(tool)).await
    }

    // --- Plugins (the server's admins)

    /// The plugins: those installed, then the files of the plugins folder not
    /// installed (`installed` false, their id is their file).
    pub async fn get_plugins(&self) -> Result<Vec<Plugin>> {
        self.client.run(calls::get_plugins()).await
    }

    /// Installs a plugin file of the plugins folder and returns the plugin.
    pub async fn install_plugin(&self, plugin: &PluginForInstall) -> Result<Plugin> {
        self.client.run(calls::install_plugin(plugin)?).await
    }

    /// Changes an installed plugin (its libraries, credential, parameters) and
    /// returns it.
    pub async fn update_plugin(&self, plugin: &str, update: &PluginForUpdate) -> Result<Plugin> {
        self.client.run(calls::update_plugin(plugin, update)?).await
    }

    /// Uninstalls a plugin: its file stays in the plugins folder.
    pub async fn uninstall_plugin(&self, plugin: &str) -> Result<()> {
        self.client.run(calls::uninstall_plugin(plugin)).await
    }

    /// Deletes a plugin file that is not installed (`plugin` is its id, its file).
    pub async fn delete_plugin_file(&self, plugin: &str) -> Result<()> {
        self.client.run(calls::delete_plugin_file(plugin)).await
    }

    /// Reads the plugins folder again.
    pub async fn reload_plugins(&self) -> Result<()> {
        self.client.run(calls::reload_plugins()).await
    }

    /// Loads an installed plugin's file again and returns the plugin.
    pub async fn reload_plugin(&self, plugin: &str) -> Result<Plugin> {
        self.client.run(calls::reload_plugin(plugin)).await
    }

    /// Downloads the latest release of an installed plugin from its repository and
    /// returns the plugin.
    pub async fn update_plugin_from_repo(&self, plugin: &str) -> Result<Plugin> {
        self.client
            .run(calls::update_plugin_from_repo(plugin))
            .await
    }

    /// Downloads a plugin's latest release from its GitHub repository into the
    /// plugins folder.
    pub async fn add_plugin_from_repo(&self, url: &str) -> Result<()> {
        self.client.run(calls::add_plugin_from_repo(url)).await
    }

    /// Adds a plugin file (`.wasm`, or a `.zip` of one) to the plugins folder. The
    /// server lists it once the plugins are read again ([`Self::reload_plugins`]).
    pub async fn upload_plugin(&self, file_name: &str, data: Vec<u8>) -> Result<()> {
        self.client.run(calls::upload_plugin(file_name, data)).await
    }

    /// The credentials kept by the server (the server's admins).
    pub async fn get_credentials(&self) -> Result<Vec<Credential>> {
        self.client.run(calls::get_credentials()).await
    }

    /// Creates a credential (the server gives its id, `credential.id` is not read) and
    /// returns it.
    pub async fn add_credential(&self, credential: &Credential) -> Result<Credential> {
        self.client.run(calls::add_credential(credential)?).await
    }

    /// Changes the credential `credential.id` (its kind stays) and returns it. Any
    /// change is signing in again: the server clears its refusal.
    pub async fn update_credential(&self, credential: &Credential) -> Result<Credential> {
        self.client.run(calls::update_credential(credential)?).await
    }

    /// The sites gallery-dl reads, each with its plugin's id once added (the server's
    /// admins). A 503 while the server downloads the list.
    pub async fn get_gallery_dl_sites(&self) -> Result<Vec<GalleryDlSite>> {
        self.client.run(calls::get_gallery_dl_sites()).await
    }

    /// Adds a gallery-dl site (its `category`): the server makes its plugin and
    /// returns it, or returns it when it is added already.
    pub async fn add_gallery_dl_site(&self, category: &str) -> Result<Plugin> {
        self.client.run(calls::add_gallery_dl_site(category)).await
    }

    // --- Blockers and site sessions (the server's admins)

    /// What the server needs a person for before some of its work goes on (an
    /// anti-bot check, a sign-in), oldest first, each with the work waiting on it.
    /// The `blockers` events tell the changes. See [`app::blockers`](crate::app::blockers)
    /// (feature `app`).
    pub async fn get_blockers(&self) -> Result<Vec<Blocker>> {
        self.client.run(calls::get_blockers()).await
    }

    /// Closes a blocker without solving it: its waiting work fails. The blocker
    /// closed; `NotFound` when it is not open.
    pub async fn dismiss_blocker(&self, blocker: &str) -> Result<Blocker> {
        self.client.run(calls::dismiss_blocker(blocker)).await
    }

    /// The sites' sessions (a site's anti-bot check passed in a browser: its cookies
    /// and that browser's user agent), by domain.
    pub async fn get_site_sessions(&self) -> Result<Vec<SiteSession>> {
        self.client.run(calls::get_site_sessions()).await
    }

    /// Stores a site's session, replacing the one of its domain: the session stored
    /// (its domain as the server keeps it, `stored` set). The server closes the
    /// `verify` blockers it solves and runs their work again.
    pub async fn set_site_session(&self, session: &SiteSession) -> Result<SiteSession> {
        self.client.run(calls::set_site_session(session)?).await
    }

    /// Removes the session of `domain`: the session removed; `NotFound` when there is
    /// none.
    pub async fn remove_site_session(&self, domain: &str) -> Result<SiteSession> {
        self.client.run(calls::remove_site_session(domain)).await
    }

    /// A [`LibraryApi`] for `library`.
    pub fn library(&self, library: ServerLibraryForRead) -> LibraryApi {
        LibraryApi::new(self.client.clone(), library)
    }
}

/// The calls of [`ServerApi`] as [`Call`](crate::Call)s, for a host that sends
/// requests itself (see [`crate::call`]). Their requests carry no token.
pub mod calls {
    use std::time::Duration;

    use crate::call::Call;
    use crate::error::{Error, Result};
    use crate::library::path_segment;
    use crate::transport::{Body, Request};
    use crate::types::backup::{
        Backup, BackupForAdd, BackupForUpdate, BackupRestoreRequest, BackupWithStatus,
        RestoreStatus,
    };
    use crate::types::blocker::{Blocker, SiteSession};
    use crate::types::credential::Credential;
    use crate::types::gallery_dl::GalleryDlSite;
    use crate::types::library::{ServerLibraryForAdd, ServerLibraryForRead};
    use crate::types::plugin::{Plugin, PluginForInstall, PluginForUpdate, PluginRepoAdd};
    use crate::types::server_tool::{ServerTool, ServerToolId};
    use crate::types::watched::Watched;

    fn body(value: &impl serde::Serialize) -> Result<serde_json::Value> {
        serde_json::to_value(value)
            .map_err(|e| Error::transport(format!("invalid request body: {e}")))
    }

    /// [`super::ServerApi::get_libraries`].
    pub fn get_libraries() -> Call<Vec<ServerLibraryForRead>> {
        Call::json(Request::get("/libraries"))
    }

    /// [`super::ServerApi::get_library`].
    pub fn get_library(library: &str) -> Call<ServerLibraryForRead> {
        Call::json(Request::get(format!(
            "/libraries/{}",
            path_segment(library)
        )))
    }

    /// [`super::ServerApi::add_library`].
    pub fn add_library(library: &ServerLibraryForAdd) -> Result<Call<ServerLibraryForRead>> {
        let body = serde_json::to_value(library)
            .map_err(|e| Error::transport(format!("invalid request body: {e}")))?;
        Ok(Call::json(Request::post("/libraries").json(body)))
    }

    /// [`super::ServerApi::ping`].
    pub fn ping(timeout: Option<Duration>) -> Call<()> {
        let mut request = Request::get("/ping");
        request.timeout = timeout;
        Call::empty(request)
    }

    /// [`super::ServerApi::get_history`].
    pub fn get_history() -> Call<Vec<Watched>> {
        Call::json(Request::get("/users/me/history"))
    }

    /// [`super::ServerApi::set_library_hidden`].
    pub fn set_library_hidden(library: &str, hidden: bool) -> Call<()> {
        let path = if hidden {
            "/users/me/hidelibrary"
        } else {
            "/users/me/unhidelibrary"
        };
        Call::empty(Request::post(path).json(serde_json::json!({ "library": library })))
    }
    /// [`super::ServerApi::get_backups`].
    pub fn get_backups() -> Call<Vec<BackupWithStatus>> {
        Call::json(Request::get("/backups"))
    }

    /// [`super::ServerApi::add_backup`].
    pub fn add_backup(backup: &BackupForAdd) -> Result<Call<Backup>> {
        Ok(Call::json(Request::post("/backups").json(body(backup)?)))
    }

    /// [`super::ServerApi::update_backup`].
    pub fn update_backup(backup: &str, update: &BackupForUpdate) -> Result<Call<Backup>> {
        let path = format!("/backups/{}", path_segment(backup));
        Ok(Call::json(Request::patch(path).json(body(update)?)))
    }

    /// [`super::ServerApi::remove_backup`].
    pub fn remove_backup(backup: &str) -> Call<()> {
        Call::empty(Request::delete(format!(
            "/backups/{}",
            path_segment(backup)
        )))
    }

    /// [`super::ServerApi::start_backup`].
    pub fn start_backup(backup: &str) -> Call<()> {
        Call::empty(Request::get(format!(
            "/backups/{}/start",
            path_segment(backup)
        )))
    }

    /// [`super::ServerApi::restore_backup`].
    pub fn restore_backup(request: &BackupRestoreRequest) -> Result<Call<RestoreStatus>> {
        Ok(Call::json(
            Request::post("/backups/restore").json(body(request)?),
        ))
    }

    /// [`super::ServerApi::get_restores`].
    pub fn get_restores() -> Call<Vec<RestoreStatus>> {
        Call::json(Request::get("/backups/restore"))
    }

    /// [`super::ServerApi::get_tools`].
    pub fn get_tools() -> Call<Vec<ServerTool>> {
        Call::json(Request::get("/tools"))
    }

    /// [`super::ServerApi::update_tool`].
    pub fn update_tool(tool: ServerToolId) -> Call<ServerTool> {
        Call::json(Request::post(format!("/tools/{}/update", tool.as_str())))
    }

    /// [`super::ServerApi::get_plugins`].
    pub fn get_plugins() -> Call<Vec<Plugin>> {
        Call::json(Request::get("/plugins"))
    }

    /// [`super::ServerApi::install_plugin`].
    pub fn install_plugin(plugin: &PluginForInstall) -> Result<Call<Plugin>> {
        Ok(Call::json(
            Request::post("/plugins/install").json(body(plugin)?),
        ))
    }

    /// [`super::ServerApi::update_plugin`].
    pub fn update_plugin(plugin: &str, update: &PluginForUpdate) -> Result<Call<Plugin>> {
        let path = format!("/plugins/{}", path_segment(plugin));
        Ok(Call::json(Request::patch(path).json(body(update)?)))
    }

    /// [`super::ServerApi::uninstall_plugin`].
    pub fn uninstall_plugin(plugin: &str) -> Call<()> {
        Call::empty(Request::delete(format!(
            "/plugins/{}",
            path_segment(plugin)
        )))
    }

    /// [`super::ServerApi::delete_plugin_file`].
    pub fn delete_plugin_file(plugin: &str) -> Call<()> {
        Call::empty(Request::delete(format!(
            "/plugins/{}/file",
            path_segment(plugin)
        )))
    }

    /// [`super::ServerApi::reload_plugins`].
    pub fn reload_plugins() -> Call<()> {
        Call::empty(Request::get("/plugins/reload"))
    }

    /// [`super::ServerApi::reload_plugin`].
    pub fn reload_plugin(plugin: &str) -> Call<Plugin> {
        Call::json(Request::get(format!(
            "/plugins/{}/reload",
            path_segment(plugin)
        )))
    }

    /// [`super::ServerApi::update_plugin_from_repo`].
    pub fn update_plugin_from_repo(plugin: &str) -> Call<Plugin> {
        Call::json(Request::get(format!(
            "/plugins/{}/reporefresh",
            path_segment(plugin)
        )))
    }

    /// [`super::ServerApi::add_plugin_from_repo`].
    pub fn add_plugin_from_repo(url: &str) -> Call<()> {
        let repo = PluginRepoAdd {
            url: url.trim().to_owned(),
        };
        Call::empty(Request::post("/plugins/upload/repo").json(serde_json::json!(repo)))
    }

    /// [`super::ServerApi::upload_plugin`]: the file as a `multipart/form-data` part
    /// named `file`.
    pub fn upload_plugin(file_name: &str, data: Vec<u8>) -> Call<()> {
        let mut boundary = "redseat-plugin-upload".to_owned();
        while data
            .windows(boundary.len())
            .any(|window| window == boundary.as_bytes())
        {
            boundary.push('x');
        }
        let name = file_name.replace(['"', '\r', '\n'], "_");
        let mut multipart = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        multipart.extend_from_slice(&data);
        multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut request = Request::post("/plugins/upload");
        request.body = Some(Body::Bytes {
            content_type: format!("multipart/form-data; boundary={boundary}"),
            data: multipart,
        });
        Call::empty(request)
    }

    /// [`super::ServerApi::get_credentials`].
    pub fn get_credentials() -> Call<Vec<Credential>> {
        Call::json(Request::get("/credentials"))
    }

    /// [`super::ServerApi::add_credential`].
    pub fn add_credential(credential: &Credential) -> Result<Call<Credential>> {
        Ok(Call::json(
            Request::post("/credentials").json(body(credential)?),
        ))
    }

    /// [`super::ServerApi::update_credential`].
    pub fn update_credential(credential: &Credential) -> Result<Call<Credential>> {
        let path = format!("/credentials/{}", path_segment(&credential.id));
        Ok(Call::json(Request::patch(path).json(body(credential)?)))
    }

    /// [`super::ServerApi::get_gallery_dl_sites`].
    pub fn get_gallery_dl_sites() -> Call<Vec<GalleryDlSite>> {
        Call::json(Request::get("/plugins/gallerydl/sites"))
    }

    /// [`super::ServerApi::add_gallery_dl_site`].
    pub fn add_gallery_dl_site(category: &str) -> Call<Plugin> {
        Call::json(Request::post(format!(
            "/plugins/gallerydl/sites/{}",
            path_segment(category)
        )))
    }

    /// [`super::ServerApi::get_blockers`].
    pub fn get_blockers() -> Call<Vec<Blocker>> {
        Call::json(Request::get("/blockers"))
    }

    /// [`super::ServerApi::dismiss_blocker`].
    pub fn dismiss_blocker(blocker: &str) -> Call<Blocker> {
        Call::json(Request::delete(format!(
            "/blockers/{}",
            path_segment(blocker)
        )))
    }

    /// [`super::ServerApi::get_site_sessions`].
    pub fn get_site_sessions() -> Call<Vec<SiteSession>> {
        Call::json(Request::get("/sessions"))
    }

    /// [`super::ServerApi::set_site_session`].
    pub fn set_site_session(session: &SiteSession) -> Result<Call<SiteSession>> {
        Ok(Call::json(Request::put("/sessions").json(body(session)?)))
    }

    /// [`super::ServerApi::remove_site_session`].
    pub fn remove_site_session(domain: &str) -> Call<SiteSession> {
        Call::json(Request::delete(format!(
            "/sessions/{}",
            path_segment(domain)
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientOptions;
    use crate::cloud::ServerToken;
    use crate::test_support::FakeTransport;
    use crate::transport::{Body, Method};
    use crate::types::library::LibraryType;

    #[tokio::test]
    async fn hides_and_shows_a_library_again() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!({"ok": true}))));
        let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let server = ServerApi::new(client);
        server.set_library_hidden("lib1", true).await.unwrap();
        server.set_library_hidden("lib1", false).await.unwrap();

        let requests = fake.requests();
        let body = Some(Body::Json(serde_json::json!({"library": "lib1"})));
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(requests[0].path, "/users/me/hidelibrary");
        assert_eq!(requests[0].body, body);
        assert_eq!(requests[1].method, Method::Post);
        assert_eq!(requests[1].path, "/users/me/unhidelibrary");
        assert_eq!(requests[1].body, body);
    }

    #[test]
    fn tool_calls() {
        use crate::types::server_tool::ServerToolId;
        let list = calls::get_tools().request;
        assert_eq!((list.method, list.path.as_str()), (Method::Get, "/tools"));
        let update = calls::update_tool(ServerToolId::GalleryDl).request;
        assert_eq!(update.method, Method::Post);
        assert_eq!(update.path, "/tools/galleryDl/update");
    }

    #[tokio::test]
    async fn backup_and_plugin_calls() {
        let fake =
            FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!({"data": "ok"}))));
        let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let server = ServerApi::new(client);
        server.start_backup("b/1").await.unwrap();
        server.remove_backup("b").await.unwrap();
        server.uninstall_plugin("p").await.unwrap();
        server.delete_plugin_file("plugin_x.wasm").await.unwrap();
        server
            .add_plugin_from_repo(" https://github.com/a/b ")
            .await
            .unwrap();
        server
            .upload_plugin("my \"plugin\".wasm", b"\0asm".to_vec())
            .await
            .unwrap();

        let requests = fake.requests();
        let calls: Vec<_> = (requests.iter())
            .map(|r| (r.method, r.path.as_str()))
            .collect();
        assert_eq!(
            calls,
            [
                (Method::Get, "/backups/b%2F1/start"),
                (Method::Delete, "/backups/b"),
                (Method::Delete, "/plugins/p"),
                (Method::Delete, "/plugins/plugin_x.wasm/file"),
                (Method::Post, "/plugins/upload/repo"),
                (Method::Post, "/plugins/upload"),
            ]
        );
        assert_eq!(
            requests[4].body,
            Some(Body::Json(
                serde_json::json!({"url": "https://github.com/a/b"})
            ))
        );
        let Some(Body::Bytes { content_type, data }) = &requests[5].body else {
            panic!("not a multipart body");
        };
        assert_eq!(
            content_type,
            "multipart/form-data; boundary=redseat-plugin-upload"
        );
        let data = String::from_utf8_lossy(data);
        assert!(data.starts_with(
            "--redseat-plugin-upload\r\nContent-Disposition: form-data; name=\"file\"; filename=\"my _plugin_.wasm\"\r\n"
        ));
        assert!(data.ends_with("\0asm\r\n--redseat-plugin-upload--\r\n"));
    }

    #[tokio::test]
    async fn restore_calls() {
        use crate::types::backup::{BackupRestoreRequest, RestorePhase};
        let status = serde_json::json!({"phase": "listing", "current": 0, "total": 0,
            "restored": 0, "missing": 0, "failed": 0});
        let fake = FakeTransport::new(move |request| {
            Ok(FakeTransport::json(match request.method {
                Method::Get => serde_json::json!([status]),
                _ => status.clone(),
            }))
        });
        let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let server = ServerApi::new(client);
        let request = BackupRestoreRequest {
            source: "PathProvider".into(),
            plugin: None,
            credentials: None,
            path: "/b".into(),
            password: "kept".into(),
            copy: false,
        };
        let started = server.restore_backup(&request).await.unwrap();
        assert_eq!(started.phase, RestorePhase::Listing);
        assert_eq!(server.get_restores().await.unwrap().len(), 1);
        let requests = fake.requests();
        assert_eq!(
            (requests[0].method, requests[0].path.as_str()),
            (Method::Post, "/backups/restore")
        );
        assert_eq!(
            requests[0].body,
            Some(Body::Json(
                serde_json::json!({"source": "PathProvider", "path": "/b", "password": "kept"})
            ))
        );
    }

    #[tokio::test]
    async fn blocker_and_session_calls() {
        use crate::types::blocker::{BlockerNeed, SiteSession};
        let blocker = serde_json::json!({"id": "b/1", "need": {"type": "verify",
            "domain": "a.example", "url": "https://a.example/check"}, "opened": 5});
        let session = serde_json::json!({"domain": "a.example", "userAgent": "UA",
            "cookies": [], "stored": 7});
        let fake = FakeTransport::new(move |request| {
            Ok(FakeTransport::json(
                match (request.method, request.path.as_str()) {
                    (Method::Get, "/blockers") => serde_json::json!([blocker]),
                    (Method::Delete, "/blockers/b%2F1") => blocker.clone(),
                    (Method::Get, "/sessions") => serde_json::json!([session]),
                    (Method::Put, "/sessions") | (Method::Delete, "/sessions/a.example") => {
                        session.clone()
                    }
                    other => panic!("unexpected {other:?}"),
                },
            ))
        });
        let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let server = ServerApi::new(client);
        let blockers = server.get_blockers().await.unwrap();
        assert!(
            matches!(&blockers[0].need, BlockerNeed::Verify { domain, .. } if domain == "a.example")
        );
        assert_eq!(server.dismiss_blocker("b/1").await.unwrap().id, "b/1");
        assert_eq!(server.get_site_sessions().await.unwrap()[0].stored, 7);
        let sent = SiteSession {
            domain: "a.example".into(),
            user_agent: "UA".into(),
            ..Default::default()
        };
        assert_eq!(server.set_site_session(&sent).await.unwrap().stored, 7);
        assert_eq!(
            server
                .remove_site_session("a.example")
                .await
                .unwrap()
                .domain,
            "a.example"
        );

        let requests = fake.requests();
        let calls: Vec<_> = (requests.iter())
            .map(|r| (r.method, r.path.as_str()))
            .collect();
        assert_eq!(
            calls,
            [
                (Method::Get, "/blockers"),
                (Method::Delete, "/blockers/b%2F1"),
                (Method::Get, "/sessions"),
                (Method::Put, "/sessions"),
                (Method::Delete, "/sessions/a.example"),
            ]
        );
        assert_eq!(
            requests[3].body,
            Some(Body::Json(serde_json::json!({
                "domain": "a.example", "userAgent": "UA", "cookies": [], "stored": 0
            })))
        );
        assert!(
            requests
                .iter()
                .enumerate()
                .all(|(i, r)| i == 3 || r.body.is_none())
        );
    }

    #[tokio::test]
    async fn pings_and_reads_the_history() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/ping" => serde_json::json!({"result": {"success": true}}),
                "/users/me/history" => serde_json::json!([
                    {"type": "movie", "id": "movie:imdb/tt0078748", "userRef": "u1",
                     "date": 1700, "modified": 1800}
                ]),
                other => panic!("unexpected {other}"),
            }))
        });
        let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let server = ServerApi::new(client);
        server.ping(None).await.unwrap();
        server.ping(Some(Duration::from_secs(2))).await.unwrap();
        let history = server.get_history().await.unwrap();
        assert_eq!(
            history[0].kind,
            rs_plugin_common_interfaces::MediaType::Movie
        );
        assert_eq!(history[0].id, "movie:imdb/tt0078748");
        assert_eq!(history[0].date, 1700);

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Get);
        assert_eq!(requests[0].path, "/ping");
        assert_eq!(requests[0].timeout, None);
        assert_eq!(requests[1].timeout, Some(Duration::from_secs(2)));
        assert_eq!(requests[2].method, Method::Get);
        assert_eq!(requests[2].path, "/users/me/history");
        assert!(requests[2].query.is_empty());
        assert_eq!(requests[2].body, None);
    }

    #[tokio::test]
    async fn reads_libraries_with_and_without_settings() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(request.path, "/libraries");
            Ok(FakeTransport::json(serde_json::json!([
                {"id": "a", "name": "Photos", "source": "PathProvider", "type": "photos",
                 "crypt": true, "settings": {}, "roles": ["admin"], "passwordProtected": false},
                {"id": "b", "name": "Movies", "source": "PathProvider", "type": "movies",
                 "roles": ["read"], "passwordProtected": false, "hidden": true}
            ])))
        });
        let client = crate::RedseatClient::new(ClientOptions::new(fake));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let libraries = ServerApi::new(client).get_libraries().await.unwrap();
        assert_eq!(libraries.len(), 2);
        assert_eq!(libraries[0].crypt, Some(true));
        assert!(libraries[0].settings.is_some());
        assert!(libraries[1].settings.is_none());
        assert_eq!(libraries[1].kind, LibraryType::Movies);
        assert!(libraries[1].hidden);
    }
}
