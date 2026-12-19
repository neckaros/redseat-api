//! The Plugins page of a server's settings: the web app's `settings/extensions` page
//! with `PluginCard.svelte`. What a plugin's card says ([`capability_label`],
//! [`version`]), the type filter ([`kinds`], [`of_kind`]), the changes its buttons make ([`install`], [`add_library`],
//! [`set_credential`]...), its parameters as typed ([`ParamsForm`]), and adding a
//! plugin from its GitHub repository ([`repo_error`]).
//!
//! Only the server's admins manage plugins: the server refuses the others
//! ([`backups::for_admins_only`](crate::app::backups::for_admins_only)).

use rs_plugin_common_interfaces::{CredentialType, CustomParam, CustomParamTypes, PluginType};

use crate::app::sites::is_site;
use crate::types::credential::Credential;
use crate::types::library::{LibrarySignIn, ServerLibraryForRead};
use crate::types::plugin::{Plugin, PluginForInstall, PluginForUpdate};
use crate::{Error, ErrorKind};

#[cfg(test)]
mod tests;

/// What the page says under its title.
pub const DESCRIPTION: &str =
    "Plugins add metadata sources, link parsers, downloaders, storage and video conversion.";

/// What the page says without plugins.
pub const EMPTY: &str = "No plugins yet. Add one from its GitHub repository or from a file.";

/// What the type filter says when it shows every plugin.
pub const ALL_KINDS: &str = "All types";

/// What the repository field shows while empty.
pub const REPO_PLACEHOLDER: &str = "https://github.com/owner/plugin-name";

/// The plugin files the server takes.
pub const FILE_EXTENSIONS: [&str; 2] = ["wasm", "zip"];

/// Why an action on plugins failed: "Couldn’t install the plugin: the server can’t be
/// reached."
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => "the server can’t be reached.".to_owned(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized => {
            "only the server's admins manage plugins.".to_owned()
        }
        ErrorKind::NotFound => "this plugin no longer exists.".to_owned(),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

/// What a plugin does: "Metadata", "Storage".
pub fn capability_label(kind: &PluginType) -> &'static str {
    match kind {
        PluginType::ImageClassification => "Image classification",
        PluginType::UrlParser => "Link parser",
        PluginType::Request => "Downloads",
        PluginType::Lookup => "Search",
        PluginType::LookupMetadata => "Metadata",
        PluginType::Provider => "Storage",
        PluginType::VideoConvert => "Video conversion",
        PluginType::Other => "Other",
    }
}

/// Its version: "v3".
pub fn version(plugin: &Plugin) -> String {
    format!("v{}", plugin.version)
}

/// The plugins, installed first, each by name. The gallery-dl sites' are left out:
/// they are on the Sites page ([`sites`](crate::app::sites)).
pub fn sorted(plugins: &[Plugin]) -> Vec<&Plugin> {
    let mut list: Vec<_> = plugins.iter().filter(|plugin| !is_site(plugin)).collect();
    list.sort_by_key(|plugin| (!plugin.installed, plugin.name.to_lowercase()));
    list
}

/// Every kind of plugin, in the order the type filter lists them.
pub const KINDS: [PluginType; 8] = [
    PluginType::LookupMetadata,
    PluginType::Lookup,
    PluginType::Request,
    PluginType::UrlParser,
    PluginType::Provider,
    PluginType::VideoConvert,
    PluginType::ImageClassification,
    PluginType::Other,
];

/// The type filter's choices: the kinds of the plugins the page shows ([`sorted`]),
/// each with how many have it, in [`KINDS`] order. A plugin of several kinds counts
/// in each.
pub fn kinds(plugins: &[Plugin]) -> Vec<(PluginType, usize)> {
    let shown = sorted(plugins);
    KINDS
        .into_iter()
        .map(|kind| {
            let count = shown
                .iter()
                .filter(|p| p.capabilities.contains(&kind))
                .count();
            (kind, count)
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

/// The kind the type filter keeps, while a plugin the page shows still has it: once
/// the last one is gone, the filter shows them all again.
pub fn chosen_kind(plugins: &[Plugin], kind: Option<&PluginType>) -> Option<PluginType> {
    let kind = kind?;
    (sorted(plugins).iter())
        .any(|p| p.capabilities.contains(kind))
        .then(|| kind.clone())
}

/// The type filter's label: "All types", or "Metadata (3)".
pub fn kind_filter_label(plugins: &[Plugin], kind: Option<&PluginType>) -> String {
    match chosen_kind(plugins, kind) {
        None => ALL_KINDS.to_owned(),
        Some(kind) => {
            let count = (sorted(plugins).iter())
                .filter(|p| p.capabilities.contains(&kind))
                .count();
            format!("{} ({count})", capability_label(&kind))
        }
    }
}

/// The plugins the page shows with the type filter on `kind` ([`chosen_kind`]): those
/// of [`sorted`] that have it, or all of them.
pub fn of_kind<'a>(plugins: &'a [Plugin], kind: Option<&PluginType>) -> Vec<&'a Plugin> {
    let kind = chosen_kind(plugins, kind);
    let mut list = sorted(plugins);
    if let Some(kind) = kind {
        list.retain(|p| p.capabilities.contains(&kind));
    }
    list
}

/// What installs a plugin file the server found in its plugins folder.
pub fn install(plugin: &Plugin) -> PluginForInstall {
    PluginForInstall {
        path: plugin.id.clone(),
        kind: plugin.capabilities.first().cloned().unwrap_or_default(),
    }
}

/// The question before uninstalling a plugin.
pub fn uninstall_title(name: &str) -> String {
    format!("Uninstall “{name}”?")
}

/// What uninstalling does.
pub const UNINSTALL_DESCRIPTION: &str = "Its libraries, credential and parameters are forgotten. Its file stays: it can be installed again.";

/// The question before deleting a plugin file.
pub fn delete_title(name: &str) -> String {
    format!("Delete the file of “{name}”?")
}

/// What deleting the file does.
pub const DELETE_DESCRIPTION: &str = "The plugin's file is deleted from the server.";

// --- Libraries and credential

/// Adds a library to the plugin's.
pub fn add_library(library: &str) -> PluginForUpdate {
    PluginForUpdate {
        add_libraries: Some(vec![library.to_owned()]),
        ..Default::default()
    }
}

/// Takes a library out of the plugin's.
pub fn remove_library(library: &str) -> PluginForUpdate {
    PluginForUpdate {
        remove_libraries: Some(vec![library.to_owned()]),
        ..Default::default()
    }
}

/// Gives the plugin a credential.
pub fn set_credential(credential: &str) -> PluginForUpdate {
    PluginForUpdate {
        credential: Some(credential.to_owned()),
        ..Default::default()
    }
}

/// Takes the plugin's credential off.
pub fn remove_credential() -> PluginForUpdate {
    PluginForUpdate {
        remove_credential: true,
        ..Default::default()
    }
}

/// Whether the plugin takes a credential.
pub fn takes_credential(plugin: &Plugin) -> bool {
    plugin.credential_type.is_some()
}

/// The credentials the plugin can use: those of its kind (a token, a password...).
pub fn credential_choices<'a>(
    plugin: &Plugin,
    credentials: &'a [Credential],
) -> Vec<&'a Credential> {
    let Some(kind) = &plugin.credential_type else {
        return Vec::new();
    };
    credentials
        .iter()
        .filter(|credential| {
            std::mem::discriminant(&credential.kind) == std::mem::discriminant(kind)
        })
        .collect()
}

/// The name of the plugin's credential, when it has one.
pub fn credential_name(plugin: &Plugin, credentials: &[Credential]) -> Option<String> {
    let id = plugin.credential.as_ref()?;
    Some(
        credentials
            .iter()
            .find(|credential| &credential.id == id)
            .map_or_else(|| id.clone(), |credential| credential.name.clone()),
    )
}

/// What kind of credential it takes: "A token", "A sign-in".
pub fn credential_kind_label(kind: &CredentialType) -> &'static str {
    match kind {
        CredentialType::Url => "An address",
        CredentialType::Password => "A login and password",
        CredentialType::Oauth { .. } => "A sign-in",
        CredentialType::Cookies { .. } => "A browser's cookies",
        CredentialType::Token => "A token",
    }
}

/// What the credential row says without credentials of its kind.
pub const NO_CREDENTIALS: &str = "No credential of this kind yet. Add one from the web app.";

// --- Signing in again

/// The title of a library's notice when a plugin's credential was refused.
pub const SIGN_IN_AGAIN: &str = "Sign in again";

/// A library's plugins whose credential the site refused (they answered 401): none
/// of them is used until an admin signs in again, which changes the credential.
pub fn sign_in_again(library: &ServerLibraryForRead) -> &[LibrarySignIn] {
    &library.sign_in
}

/// What a library's notice says, `None` when no plugin needs signing in again:
/// "“Bluesky (gallery-dl)” stopped: the site refused its sign-in. An admin of the
/// server has to sign in again."
pub fn sign_in_again_notice(library: &ServerLibraryForRead) -> Option<String> {
    let names: Vec<String> = (library.sign_in.iter())
        .map(|plugin| format!("“{}”", plugin.name))
        .collect();
    let (last, first) = names.split_last()?;
    let names = if first.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", first.join(", "))
    };
    let its = if first.is_empty() { "its" } else { "their" };
    Some(format!(
        "{names} stopped: the site refused {its} sign-in. An admin of the server has to sign in again."
    ))
}

// --- Parameters

/// A parameter as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamField {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
    /// Its type, with the value saved.
    param: CustomParamTypes,
    pub value: String,
}

impl ParamField {
    fn new(param: &CustomParam) -> Self {
        let value = match &param.param {
            CustomParamTypes::Text(value) | CustomParamTypes::Url(value) => {
                value.clone().unwrap_or_default()
            }
            CustomParamTypes::Integer(value) => value.map(|v| v.to_string()).unwrap_or_default(),
            CustomParamTypes::UInteger(value) => value.map(|v| v.to_string()).unwrap_or_default(),
            CustomParamTypes::Float(value) => value.map(|v| v.to_string()).unwrap_or_default(),
        };
        ParamField {
            name: param.name.clone(),
            description: param.description.clone(),
            required: param.required,
            param: param.param.clone(),
            value,
        }
    }

    /// Its label: the name, with " *" when required.
    pub fn label(&self) -> String {
        if self.required {
            format!("{} *", self.name)
        } else {
            self.name.clone()
        }
    }

    pub fn placeholder(&self) -> &'static str {
        match self.param {
            CustomParamTypes::Text(_) => "",
            CustomParamTypes::Url(_) => "https://…",
            CustomParamTypes::Integer(_) => "A whole number",
            CustomParamTypes::UInteger(_) => "A whole number, 0 or more",
            CustomParamTypes::Float(_) => "A number",
        }
    }

    /// The value typed, as its type: None when empty; an error when it isn't one.
    fn parse(&self) -> Result<CustomParamTypes, &'static str> {
        let text = self.value.trim();
        let empty = text.is_empty();
        if empty && self.required {
            return Err("Required.");
        }
        Ok(match self.param {
            CustomParamTypes::Text(_) => CustomParamTypes::Text((!empty).then(|| text.to_owned())),
            CustomParamTypes::Url(_) => CustomParamTypes::Url((!empty).then(|| text.to_owned())),
            CustomParamTypes::Integer(_) if empty => CustomParamTypes::Integer(None),
            CustomParamTypes::Integer(_) => {
                CustomParamTypes::Integer(Some(text.parse().map_err(|_| "A whole number.")?))
            }
            CustomParamTypes::UInteger(_) if empty => CustomParamTypes::UInteger(None),
            CustomParamTypes::UInteger(_) => CustomParamTypes::UInteger(Some(
                text.parse().map_err(|_| "A whole number, 0 or more.")?,
            )),
            CustomParamTypes::Float(_) if empty => CustomParamTypes::Float(None),
            CustomParamTypes::Float(_) => {
                let value: f64 = text.parse().map_err(|_| "A number.")?;
                if !value.is_finite() {
                    return Err("A number.");
                }
                CustomParamTypes::Float(Some(value))
            }
        })
    }

    pub fn error(&self) -> Option<&'static str> {
        self.parse().err()
    }
}

/// A plugin's parameters, as typed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParamsForm {
    pub fields: Vec<ParamField>,
}

impl ParamsForm {
    pub fn new(plugin: &Plugin) -> Self {
        ParamsForm {
            fields: plugin.params.iter().map(ParamField::new).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        if let Some(field) = self.fields.iter_mut().find(|field| field.name == name) {
            field.value = value.into();
        }
    }

    pub fn is_valid(&self) -> bool {
        self.fields.iter().all(|field| field.error().is_none())
    }

    /// The change, once [`Self::is_valid`]: every parameter with its value.
    pub fn update(&self) -> Option<PluginForUpdate> {
        let params = self
            .fields
            .iter()
            .map(|field| {
                Some(CustomParam {
                    name: field.name.clone(),
                    param: field.parse().ok()?,
                    description: field.description.clone(),
                    required: field.required,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(PluginForUpdate {
            params: Some(params),
            ..Default::default()
        })
    }
}

// --- Adding a plugin

/// Why a repository address is refused: the server takes `https://github.com/owner/repo`.
pub fn repo_error(url: &str) -> Option<&'static str> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .and_then(|rest| rest.strip_prefix("github.com/"));
    match path {
        Some(path) if path.split('/').filter(|s| !s.is_empty()).count() >= 2 => None,
        _ => Some("Type a GitHub repository: https://github.com/owner/repo."),
    }
}

/// What adding a plugin says once its file is on the server.
pub const ADDED: &str = "The plugin was added. Install it to use it.";
