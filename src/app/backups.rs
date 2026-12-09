//! The Backups page of a server's settings: the web app's `settings/backups` page
//! with `BackupCard.svelte`, `DialogBackupAdd.svelte` and `BackupSchedule.svelte`.
//! The backups as the server's events keep them ([`Backups`]), what a backup's card
//! says ([`BackupView`]), when it runs ([`Schedule`]), and the form that creates or
//! changes one ([`BackupForm`]).
//!
//! Only the server's admins have backups: the server refuses the others
//! ([`for_admins_only`]).

use std::collections::HashMap;

use crate::app::library_settings::Tone;
use crate::app::text;
use crate::types::ElementAction;
use crate::types::backup::{
    Backup, BackupFileProgress, BackupForAdd, BackupForUpdate, BackupMessage, BackupProcessStatus,
    BackupStatus, BackupWithStatus,
};
use crate::types::credential::Credential;
use crate::types::plugin::Plugin;
use crate::{Error, ErrorKind};
use rs_plugin_common_interfaces::PluginType;

#[cfg(test)]
mod tests;

/// What the page says under its title.
pub const DESCRIPTION: &str =
    "Copies of your libraries and of the server's data, to a folder or a storage plugin.";

/// What the page says without backups.
pub const EMPTY: &str = "No backups yet.";

/// The server's sources for a destination.
const FOLDER_SOURCE: &str = "PathProvider";
const PLUGIN_SOURCE: &str = "PluginProvider";

/// The files of a run a card shows, the latest first.
const RECENT_FILES: usize = 10;

/// Whether `error` says the user is not an admin of the server: the page is not
/// theirs.
pub fn for_admins_only(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::Forbidden | ErrorKind::Unauthorized)
}

/// Why an action on backups failed: "Couldn’t run the backup: the server can’t be
/// reached."
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => "the server can’t be reached.".to_owned(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized => {
            "only the server's admins manage backups.".to_owned()
        }
        ErrorKind::NotFound => "this backup no longer exists.".to_owned(),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

// --- The list

/// The backups, as last read and as the server's `backups` and `backups-files`
/// events change them.
#[derive(Debug, Clone, Default)]
pub struct Backups {
    list: Vec<BackupWithStatus>,
    /// The latest files of each backup's run, the latest last.
    files: HashMap<String, Vec<BackupFileProgress>>,
}

impl Backups {
    pub fn new(list: Vec<BackupWithStatus>) -> Self {
        Backups {
            list,
            files: HashMap::new(),
        }
    }

    /// The backups, by name.
    pub fn list(&self) -> Vec<&BackupWithStatus> {
        let mut list: Vec<_> = self.list.iter().collect();
        list.sort_by_key(|backup| backup.backup.name.to_lowercase());
        list
    }

    pub fn get(&self, id: &str) -> Option<&BackupWithStatus> {
        self.list.iter().find(|backup| backup.backup.id == id)
    }

    /// A `backups` event. A change without a status keeps the status known.
    pub fn apply(&mut self, message: &BackupMessage) {
        let id = &message.backup.backup.id;
        if message.action == ElementAction::Deleted {
            self.list.retain(|backup| &backup.backup.id != id);
            self.files.remove(id);
            return;
        }
        match self.list.iter_mut().find(|backup| &backup.backup.id == id) {
            Some(backup) => {
                backup.backup = message.backup.backup.clone();
                if message.backup.status.is_some() {
                    backup.status = message.backup.status.clone();
                }
            }
            None => self.list.push(message.backup.clone()),
        }
        // A new run starts with no files.
        if let Some(status) = &message.backup.status
            && status.status == BackupStatus::InProgress
            && status.current == 0
        {
            self.files.remove(id);
        }
    }

    /// A backup just created or changed, as the server answered.
    pub fn saved(&mut self, backup: Backup) {
        self.apply(&BackupMessage {
            action: ElementAction::Updated,
            backup: BackupWithStatus {
                backup,
                status: None,
            },
        });
    }

    /// A `backups-files` event.
    pub fn file(&mut self, progress: BackupFileProgress) {
        let files = self.files.entry(progress.backup.clone()).or_default();
        match files.iter_mut().find(|file| file.id == progress.id) {
            Some(file) => {
                // The light events leave the name out.
                let name = file.name.take();
                *file = progress;
                if file.name.is_none() {
                    file.name = name;
                }
            }
            None => {
                files.push(progress);
                if files.len() > RECENT_FILES {
                    files.remove(0);
                }
            }
        }
    }

    /// The latest files of `backup`'s run, the latest first: their name and how far
    /// each went ("12 MB", "Failed").
    pub fn files(&self, backup: &str) -> Vec<(String, String)> {
        let Some(files) = self.files.get(backup) else {
            return Vec::new();
        };
        files
            .iter()
            .rev()
            .map(|file| {
                let name = file.name.clone().unwrap_or_else(|| file.file.clone());
                let state = match (&file.status, file.size) {
                    (BackupStatus::Error, _) => "Failed".to_owned(),
                    (BackupStatus::Done, Some(size)) => text::bytes(size),
                    (BackupStatus::Done, None) => "Done".to_owned(),
                    (_, Some(size)) if size > 0 => {
                        let share = (file.progress as f64 / size as f64).clamp(0., 1.);
                        format!("{:.0}%", share * 100.)
                    }
                    _ => "Sending…".to_owned(),
                };
                (name, state)
            })
            .collect()
    }
}

// --- A backup's card

/// What a backup's card says.
pub struct BackupView<'a> {
    pub backup: &'a Backup,
    pub status: Option<&'a BackupProcessStatus>,
}

impl<'a> BackupView<'a> {
    pub fn new(backup: &'a BackupWithStatus) -> Self {
        BackupView {
            backup: &backup.backup,
            status: backup.status.as_ref(),
        }
    }

    /// "Library backup" or "Server backup".
    pub fn kind(&self) -> &'static str {
        if self.backup.library.is_some() {
            "Library backup"
        } else {
            "Server backup"
        }
    }

    pub fn running(&self) -> bool {
        self.status
            .is_some_and(|status| status.status == BackupStatus::InProgress)
    }

    pub fn badge(&self) -> (&'static str, Tone) {
        match self.status.map(|status| &status.status) {
            Some(BackupStatus::InProgress) => ("In progress", Tone::Info),
            Some(BackupStatus::Done) => ("Done", Tone::Success),
            Some(BackupStatus::Error) => ("Failed", Tone::Danger),
            Some(BackupStatus::Idle) | None => ("Ready", Tone::Muted),
        }
    }

    /// Whether its files are encrypted: by the backup's password, or as the
    /// library's are (`library_encrypted`).
    pub fn encryption(&self, library_encrypted: bool) -> &'static str {
        if self
            .backup
            .password
            .as_deref()
            .is_some_and(|p| !p.is_empty())
        {
            "Encrypted"
        } else if library_encrypted {
            "Library encrypted"
        } else {
            "Not encrypted"
        }
    }

    /// Where it goes: "Folder on the server", or the plugin's name.
    pub fn destination(&self, plugins: &[Plugin]) -> String {
        match &self.backup.plugin {
            Some(plugin) if self.backup.source == PLUGIN_SOURCE => plugins
                .iter()
                .find(|p| &p.id == plugin)
                .map_or_else(|| plugin.clone(), |p| p.name.clone()),
            _ => "Folder on the server".to_owned(),
        }
    }

    /// The name of its credentials, when it has some.
    pub fn credentials(&self, credentials: &[Credential]) -> Option<String> {
        let id = self.backup.credentials.as_ref()?;
        Some(
            credentials
                .iter()
                .find(|c| &c.id == id)
                .map_or_else(|| id.clone(), |c| c.name.clone()),
        )
    }

    /// When it runs: "Every day at 02:00 UTC", "Manual only".
    pub fn schedule(&self) -> String {
        Schedule::parse(self.backup.schedule.as_deref()).describe()
    }

    /// When it last ran: "3 hours ago", "Never".
    pub fn last(&self, now: i64) -> String {
        match self.backup.last {
            Some(last) if last > 0 => text::ago(last, now),
            _ => "Never".to_owned(),
        }
    }

    /// What it stores: "12 GB".
    pub fn stored(&self) -> String {
        text::bytes(self.backup.size)
    }

    /// How far the run is, from 0 to 1, while it runs.
    pub fn progress(&self) -> Option<f64> {
        let status = self.status.filter(|_| self.running())?;
        let (done, total) = if status.total_size > 0 {
            (status.current_size, status.total_size)
        } else {
            (status.current, status.total.max(1))
        };
        Some((done as f64 / total as f64).clamp(0., 1.))
    }

    /// What the run did: "3 of 10 files · 1.2 GB of 4.0 GB · about 5m left".
    pub fn progress_text(&self) -> Option<String> {
        let status = self.status.filter(|_| self.running())?;
        let mut parts = vec![format!(
            "{} of {} files",
            text::thousands(status.current),
            text::thousands(status.total)
        )];
        if status.total_size > 0 {
            parts.push(format!(
                "{} of {}",
                text::bytes(status.current_size),
                text::bytes(status.total_size)
            ));
        }
        match status.estimated_remaining_seconds {
            Some(1..60) => parts.push("less than a minute left".to_owned()),
            Some(seconds @ 60..) => parts.push(format!(
                "about {} left",
                text::runtime(seconds.div_ceil(60))
            )),
            _ => {}
        }
        Some(parts.join(" · "))
    }

    /// What a failed run says.
    pub fn error(&self) -> Option<&'static str> {
        self.status
            .is_some_and(|status| status.status == BackupStatus::Error)
            .then_some(
                "The last run failed. Check the destination and the server's logs before running it again.",
            )
    }
}

/// The question before deleting a backup.
pub fn removal_title(name: &str) -> String {
    format!("Delete the backup “{name}”?")
}

/// What deleting a backup does.
pub const REMOVAL_DESCRIPTION: &str =
    "Its settings are deleted. The files it already stored stay where they are.";

/// What a run started says.
pub fn started(name: &str) -> String {
    format!("“{name}” is running.")
}

// --- When it runs

/// How often a backup runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frequency {
    Manual,
    Daily,
    Weekly,
    Monthly,
    /// A cron expression as typed.
    Custom,
}

impl Frequency {
    pub const ALL: [Frequency; 5] = [
        Frequency::Manual,
        Frequency::Daily,
        Frequency::Weekly,
        Frequency::Monthly,
        Frequency::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Frequency::Manual => "Manual only",
            Frequency::Daily => "Every day",
            Frequency::Weekly => "Every week",
            Frequency::Monthly => "Every month",
            Frequency::Custom => "Custom (cron)",
        }
    }
}

/// The days of the week, as cron numbers them (Sunday is 0).
pub const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The last day of the month a monthly backup can pick, so it runs every month.
pub const LAST_MONTH_DAY: u8 = 28;

/// When a backup runs, as the form shows it: a frequency with its time (UTC), day of
/// the week or day of the month, or a cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub frequency: Frequency,
    /// "HH:MM", UTC.
    pub time: String,
    /// 0 (Sunday) to 6.
    pub weekday: u8,
    /// 1 to [`LAST_MONTH_DAY`].
    pub day: u8,
    /// The cron expression of [`Frequency::Custom`].
    pub cron: String,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            frequency: Frequency::Manual,
            time: "02:00".to_owned(),
            weekday: 0,
            day: 1,
            cron: String::new(),
        }
    }
}

impl Schedule {
    /// The server's cron expression, as the form shows it: a plain daily, weekly or
    /// monthly run when it is one, else as typed.
    pub fn parse(cron: Option<&str>) -> Self {
        let Some(cron) = cron.map(str::trim).filter(|cron| !cron.is_empty()) else {
            return Schedule::default();
        };
        let custom = Schedule {
            frequency: Frequency::Custom,
            cron: cron.to_owned(),
            ..Schedule::default()
        };
        if cron_error(cron).is_some() {
            return custom;
        }
        let fields: Vec<&str> = cron.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return custom;
        };
        let (Ok(minute), Ok(hour)) = (minute.parse::<u8>(), hour.parse::<u8>()) else {
            return custom;
        };
        if month != "*" {
            return custom;
        }
        let time = format!("{hour:02}:{minute:02}");
        let at = |frequency| Schedule {
            frequency,
            time: time.clone(),
            cron: cron.to_owned(),
            ..Schedule::default()
        };
        match (day, weekday) {
            ("*", "*") => at(Frequency::Daily),
            ("*", weekday) => match weekday.parse::<u8>() {
                Ok(weekday @ 0..=7) => Schedule {
                    weekday: weekday % 7,
                    ..at(Frequency::Weekly)
                },
                _ => custom,
            },
            (day, "*") => match day.parse::<u8>() {
                Ok(day @ 1..=LAST_MONTH_DAY) => Schedule {
                    day,
                    ..at(Frequency::Monthly)
                },
                _ => custom,
            },
            _ => custom,
        }
    }

    /// The hour and minute of [`Self::time`], when valid.
    fn hour_minute(&self) -> Option<(u8, u8)> {
        let (hour, minute) = self.time.trim().split_once(':')?;
        let (hour, minute) = (hour.parse::<u8>().ok()?, minute.parse::<u8>().ok()?);
        (hour < 24 && minute < 60).then_some((hour, minute))
    }

    /// Why it can't be saved.
    pub fn error(&self) -> Option<&'static str> {
        match self.frequency {
            Frequency::Manual => None,
            Frequency::Custom => cron_error(&self.cron),
            _ if self.hour_minute().is_none() => Some("Type a time as HH:MM, for example 02:00."),
            Frequency::Weekly if self.weekday > 6 => Some("Choose a day of the week."),
            Frequency::Monthly if !(1..=LAST_MONTH_DAY).contains(&self.day) => {
                Some("Choose a day from 1 to 28.")
            }
            _ => None,
        }
    }

    /// The server's cron expression: None for a manual backup.
    pub fn cron(&self) -> Option<String> {
        let (hour, minute) = self.hour_minute().unwrap_or((2, 0));
        match self.frequency {
            Frequency::Manual => None,
            Frequency::Daily => Some(format!("{minute} {hour} * * *")),
            Frequency::Weekly => Some(format!("{minute} {hour} * * {}", self.weekday)),
            Frequency::Monthly => Some(format!("{minute} {hour} {} * *", self.day)),
            Frequency::Custom => Some(self.cron.split_whitespace().collect::<Vec<_>>().join(" ")),
        }
    }

    /// "Every day at 02:00 UTC", "Every Monday at 02:00 UTC", "Every month on day 1 at
    /// 02:00 UTC", "Manual only", or the cron expression.
    pub fn describe(&self) -> String {
        match self.frequency {
            Frequency::Manual => "Manual only".to_owned(),
            Frequency::Daily => format!("Every day at {} UTC", self.time),
            Frequency::Weekly => format!(
                "Every {} at {} UTC",
                WEEKDAYS[usize::from(self.weekday.min(6))],
                self.time
            ),
            Frequency::Monthly => {
                format!("Every month on day {} at {} UTC", self.day, self.time)
            }
            Frequency::Custom => format!("{} (cron, UTC)", self.cron),
        }
    }
}

/// Why a cron expression is refused: five fields (minute, hour, day of the month,
/// month, day of the week) of numbers, ranges, lists, steps, `*`, and the months' and
/// days' names. The server checks it again.
pub fn cron_error(cron: &str) -> Option<&'static str> {
    const BOUNDS: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    const MONTHS: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return Some(
            "Use five cron fields: minute, hour, day of the month, month, day of the week.",
        );
    }
    for (i, field) in fields.iter().enumerate() {
        let (min, max) = BOUNDS[i];
        let number = |text: &str| -> Option<u32> {
            if let Ok(number) = text.parse::<u32>() {
                return Some(number);
            }
            let upper = text.to_uppercase();
            let names: &[&str] = match i {
                3 => &MONTHS,
                4 => &DAYS,
                _ => &[],
            };
            let ix = names.iter().position(|name| *name == upper)? as u32;
            Some(if i == 3 { ix + 1 } else { ix })
        };
        for part in field.split(',') {
            let mut pieces = part.split('/');
            let range = pieces.next().unwrap_or_default();
            if let Some(step) = pieces.next()
                && !step.parse::<u32>().is_ok_and(|step| step >= 1)
            {
                return Some("Cron steps must be whole numbers of at least 1.");
            }
            if pieces.next().is_some() {
                return Some("Cron steps must be whole numbers of at least 1.");
            }
            if range == "*" || ((i == 2 || i == 4) && range == "?") {
                continue;
            }
            let ends: Vec<Option<u32>> = range.split('-').map(number).collect();
            let valid = match ends[..] {
                [Some(n)] => (min..=max).contains(&n),
                [Some(a), Some(b)] => {
                    (min..=max).contains(&a) && (min..=max).contains(&b) && a <= b
                }
                _ => false,
            };
            if !valid {
                return Some(match i {
                    0 => "Minutes go from 0 to 59.",
                    1 => "Hours go from 0 to 23.",
                    2 => "Days of the month go from 1 to 31.",
                    3 => "Months go from 1 to 12.",
                    _ => "Days of the week go from 0 (Sunday) to 7.",
                });
            }
        }
    }
    None
}

// --- The form

/// What a backup copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// A library's medias and database.
    Library,
    /// The server's database and configuration.
    Server,
}

impl Scope {
    pub const ALL: [Scope; 2] = [Scope::Library, Scope::Server];

    pub fn label(self) -> &'static str {
        match self {
            Scope::Library => "A library",
            Scope::Server => "The server's data",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Scope::Library => "The library's files and its database.",
            Scope::Server => "The server's database and configuration.",
        }
    }
}

/// Where a backup goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Folder,
    Plugin,
}

impl Destination {
    pub const ALL: [Destination; 2] = [Destination::Folder, Destination::Plugin];

    pub fn label(self) -> &'static str {
        match self {
            Destination::Folder => "Folder on the server",
            Destination::Plugin => "Storage plugin",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Destination::Folder => FOLDER_SOURCE,
            Destination::Plugin => PLUGIN_SOURCE,
        }
    }
}

/// The plugins a backup can store to: the installed providers.
pub fn storage_plugins(plugins: &[Plugin]) -> Vec<&Plugin> {
    plugins
        .iter()
        .filter(|plugin| plugin.installed && plugin.capabilities.contains(&PluginType::Provider))
        .collect()
}

/// A typed field of [`BackupForm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Path,
    MaxVersions,
    MaxDatabaseVersions,
    Password,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::Path => "Destination path",
            Field::MaxVersions => "Media versions",
            Field::MaxDatabaseVersions => "Database versions",
            Field::Password => "Password",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Field::Name => "",
            Field::Path => "A folder on the server, or in the plugin's storage.",
            Field::MaxVersions => "Versions kept of each media file.",
            Field::MaxDatabaseVersions => "Copies kept of the database and configuration.",
            Field::Password => "Needed to restore the backup: keep it safe.",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Field::Name => "My library backup",
            Field::Path => "/Backups",
            Field::MaxVersions => "1",
            Field::MaxDatabaseVersions => "3",
            Field::Password => "Password",
        }
    }
}

/// A backup as the form shows it: a new one, or one to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupForm {
    pub name: String,
    pub scope: Scope,
    pub library: Option<String>,
    pub destination: Destination,
    pub plugin: Option<String>,
    pub credentials: Option<String>,
    pub path: String,
    pub schedule: Schedule,
    pub max_versions: String,
    pub max_database_versions: String,
    /// Encrypts its files with [`Self::password`].
    pub encrypt: bool,
    pub password: String,
}

impl Default for BackupForm {
    fn default() -> Self {
        BackupForm {
            name: String::new(),
            scope: Scope::Library,
            library: None,
            destination: Destination::Folder,
            plugin: None,
            credentials: None,
            path: "/Backups".to_owned(),
            schedule: Schedule::default(),
            max_versions: "1".to_owned(),
            max_database_versions: "3".to_owned(),
            encrypt: false,
            password: String::new(),
        }
    }
}

impl BackupForm {
    /// A new backup.
    pub fn new() -> Self {
        BackupForm::default()
    }

    /// The backup to change.
    pub fn of(backup: &Backup) -> Self {
        let password = backup.password.clone().unwrap_or_default();
        BackupForm {
            name: backup.name.clone(),
            scope: if backup.library.is_some() {
                Scope::Library
            } else {
                Scope::Server
            },
            library: backup.library.clone(),
            destination: if backup.source == PLUGIN_SOURCE {
                Destination::Plugin
            } else {
                Destination::Folder
            },
            plugin: backup.plugin.clone(),
            credentials: backup.credentials.clone(),
            path: backup.path.clone(),
            schedule: Schedule::parse(backup.schedule.as_deref()),
            max_versions: backup.max_versions.max(1).to_string(),
            max_database_versions: backup.max_database_versions.max(1).to_string(),
            encrypt: !password.is_empty(),
            password,
        }
    }

    pub fn value(&self, field: Field) -> &str {
        match field {
            Field::Name => &self.name,
            Field::Path => &self.path,
            Field::MaxVersions => &self.max_versions,
            Field::MaxDatabaseVersions => &self.max_database_versions,
            Field::Password => &self.password,
        }
    }

    pub fn set(&mut self, field: Field, value: impl Into<String>) {
        let value = value.into();
        match field {
            Field::Name => self.name = value,
            Field::Path => self.path = value,
            Field::MaxVersions => self.max_versions = value,
            Field::MaxDatabaseVersions => self.max_database_versions = value,
            Field::Password => self.password = value,
        }
    }

    /// Whether the field applies: media versions to a library's backup, the password
    /// when it encrypts.
    pub fn shows(&self, field: Field) -> bool {
        match field {
            Field::MaxVersions => self.scope == Scope::Library,
            Field::Password => self.encrypt,
            _ => true,
        }
    }

    fn versions(value: &str) -> Option<u32> {
        value.trim().parse::<u32>().ok().filter(|n| *n >= 1)
    }

    pub fn error(&self, field: Field) -> Option<&'static str> {
        if !self.shows(field) {
            return None;
        }
        match field {
            Field::Name if self.name.trim().is_empty() => Some("Type a name."),
            Field::Path if self.path.trim().is_empty() => Some("Type where the backup goes."),
            Field::MaxVersions | Field::MaxDatabaseVersions
                if Self::versions(self.value(field)).is_none() =>
            {
                Some("A whole number, at least 1.")
            }
            Field::Password if self.password.is_empty() => Some("Type a password."),
            _ => None,
        }
    }

    /// Why the choices can't be saved: a library or a plugin missing, or the schedule.
    pub fn choice_error(&self) -> Option<&'static str> {
        if self.scope == Scope::Library && self.library.is_none() {
            return Some("Choose a library.");
        }
        if self.destination == Destination::Plugin && self.plugin.is_none() {
            return Some("Choose a storage plugin.");
        }
        self.schedule.error()
    }

    pub fn is_valid(&self) -> bool {
        let fields = [
            Field::Name,
            Field::Path,
            Field::MaxVersions,
            Field::MaxDatabaseVersions,
            Field::Password,
        ];
        fields.iter().all(|field| self.error(*field).is_none()) && self.choice_error().is_none()
    }

    fn plugin(&self) -> Option<String> {
        (self.destination == Destination::Plugin)
            .then(|| self.plugin.clone())
            .flatten()
    }

    fn credentials(&self) -> Option<String> {
        (self.destination == Destination::Plugin)
            .then(|| self.credentials.clone())
            .flatten()
    }

    fn password(&self) -> Option<String> {
        (self.encrypt && !self.password.is_empty()).then(|| self.password.clone())
    }

    /// The new backup, once [`Self::is_valid`].
    pub fn request(&self) -> BackupForAdd {
        BackupForAdd {
            name: self.name.trim().to_owned(),
            source: self.destination.source().to_owned(),
            credentials: self.credentials(),
            plugin: self.plugin(),
            library: match self.scope {
                Scope::Library => self.library.clone(),
                Scope::Server => None,
            },
            path: self.path.trim().to_owned(),
            schedule: self.schedule.cron(),
            filter: None,
            last: None,
            password: self.password(),
            max_versions: Self::versions(&self.max_versions).unwrap_or(1),
            max_database_versions: Self::versions(&self.max_database_versions).unwrap_or(3),
        }
    }

    /// What changed from `saved`, once [`Self::is_valid`]: None when nothing did. Its
    /// library and what it copies stay. A password can't be taken off: turning
    /// encryption off keeps it.
    pub fn update(&self, saved: &Backup) -> Option<BackupForUpdate> {
        let new = self.request();
        let changed = |new: &Option<String>, old: &Option<String>| {
            (new.is_some() && new != old).then(|| new.clone()).flatten()
        };
        let update = BackupForUpdate {
            name: (new.name != saved.name).then_some(new.name),
            source: (new.source != saved.source).then_some(new.source),
            plugin: changed(&new.plugin, &saved.plugin),
            credentials: changed(&new.credentials, &saved.credentials),
            path: (new.path != saved.path).then_some(new.path),
            schedule: (new.schedule != saved.schedule).then_some(new.schedule),
            password: changed(&new.password, &saved.password),
            max_versions: (self.scope == Scope::Library && new.max_versions != saved.max_versions)
                .then_some(new.max_versions),
            max_database_versions: (new.max_database_versions != saved.max_database_versions)
                .then_some(new.max_database_versions),
            ..Default::default()
        };
        let empty = update.name.is_none()
            && update.source.is_none()
            && update.plugin.is_none()
            && update.credentials.is_none()
            && update.path.is_none()
            && update.schedule.is_none()
            && update.password.is_none()
            && update.max_versions.is_none()
            && update.max_database_versions.is_none();
        (!empty).then_some(update)
    }

    /// What a save says: "“NAS” was created.", "“NAS” was saved."
    pub fn saved(name: &str, created: bool) -> String {
        if created {
            format!("“{}” was created.", name.trim())
        } else {
            format!("“{}” was saved.", name.trim())
        }
    }
}
