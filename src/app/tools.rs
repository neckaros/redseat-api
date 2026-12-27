//! The Tools page of a server's settings: the programs the server downloads and runs
//! (FFmpeg, yt-dlp, gallery-dl; the server's `docs/SERVER_TOOLS.md`), their versions and
//! their update.
//!
//! [`Tools`] is the list as read, [`ToolView`] what a program's card says. An update goes
//! on in the background of the server, which sends no event: an app reads the list again
//! every [`REFRESH`] while [`Tools::updating`].
//!
//! Only the server's admins see them ([`hidden`]).

use std::time::Duration;

use crate::app::text;
use crate::types::server_tool::{ServerTool, ServerToolError, ServerToolId};
use crate::{Error, ErrorKind};

#[cfg(test)]
mod tests;

/// What the page says under its title.
pub const DESCRIPTION: &str =
    "Programs the server downloads and runs. An update never stops what is under way.";

/// How often the list is read again while a program is being updated.
pub const REFRESH: Duration = Duration::from_secs(2);

/// Whether the server keeps the page from the user: refused (not an admin), or a server
/// without this page (404).
pub fn hidden(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized | ErrorKind::NotFound
    )
}

/// Why an action on the tools failed: "Couldn’t update FFmpeg: the server can’t be
/// reached."
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => "the server can’t be reached.".to_owned(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized => {
            "only the server's admins update its tools.".to_owned()
        }
        ErrorKind::NotFound => "the server doesn’t have this tool.".to_owned(),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

/// The programs, as last read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tools {
    list: Vec<ServerTool>,
}

impl Tools {
    /// The list the server answered, without the programs this version doesn't know.
    pub fn new(mut list: Vec<ServerTool>) -> Self {
        list.retain(|tool| tool.id != ServerToolId::Unknown);
        Tools { list }
    }

    /// A card per program, in the server's order.
    pub fn views(&self) -> Vec<ToolView<'_>> {
        self.list.iter().map(|tool| ToolView { tool }).collect()
    }

    /// Whether one is being updated: the list is read again every [`REFRESH`].
    pub fn updating(&self) -> bool {
        self.list.iter().any(|tool| tool.updating)
    }

    /// A program as the server answered its update.
    pub fn changed(&mut self, tool: ServerTool) {
        if let Some(known) = self.list.iter_mut().find(|known| known.id == tool.id) {
            *known = tool;
        }
    }
}

/// The program's name: "FFmpeg".
pub fn name(id: ServerToolId) -> &'static str {
    match id {
        ServerToolId::Ffmpeg => "FFmpeg",
        ServerToolId::YtDlp => "yt-dlp",
        ServerToolId::GalleryDl => "gallery-dl",
        ServerToolId::Unknown => "This tool",
    }
}

/// What a program's card says.
#[derive(Debug, Clone, Copy)]
pub struct ToolView<'a> {
    pub tool: &'a ServerTool,
}

impl ToolView<'_> {
    pub fn name(&self) -> &'static str {
        name(self.tool.id)
    }

    /// What it does, and whether it updates by itself.
    pub fn description(&self) -> &'static str {
        match self.tool.id {
            ServerToolId::Ffmpeg => {
                "Makes the thumbnails, conversions and streams of videos. Only updated from here."
            }
            ServerToolId::YtDlp => "Downloads videos from web pages. Updates itself every week.",
            ServerToolId::GalleryDl => {
                "Reads the posts and files of social sites. Updates itself every week."
            }
            ServerToolId::Unknown => "",
        }
    }

    /// Its version, as the program says it; "Not installed", or "Unknown version" when it
    /// is there and doesn't say.
    pub fn version(&self) -> &str {
        match (&self.tool.version, self.tool.installed) {
            (Some(version), _) => version,
            (None, Some(_)) => "Unknown version",
            (None, None) => "Not installed",
        }
    }

    /// When it was put in place: "3 days ago", "Mar 3, 2021". None when it isn't there.
    pub fn installed(&self, now: i64) -> Option<String> {
        self.tool.installed.map(|date| text::ago(date, now))
    }

    /// Its button: "Update", "Updating…", "Install".
    pub fn button(&self) -> &'static str {
        if self.tool.updating {
            "Updating…"
        } else if self.tool.installed.is_none() {
            "Install"
        } else {
            "Update"
        }
    }

    /// Why its last update failed, and what to do.
    pub fn error(&self) -> Option<String> {
        let name = self.name();
        let error = self.tool.error.filter(|_| !self.tool.updating)?;
        Some(match error {
            ServerToolError::Download => format!(
                "The new version of {name} couldn’t be downloaded. Check the server’s internet connection, then try again."
            ),
            ServerToolError::Run => format!(
                "The new version of {name} doesn’t run on this server, so it wasn’t installed."
            ),
            ServerToolError::Install => format!(
                "The new version of {name} couldn’t be installed. The server’s log says why."
            ),
            ServerToolError::Busy => format!(
                "{name} is in use, so it wasn’t updated. Try again once its downloads are done."
            ),
            ServerToolError::Unknown => {
                format!("{name} couldn’t be updated. The server’s log says why.")
            }
        })
    }
}
