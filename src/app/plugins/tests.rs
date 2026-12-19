use super::*;
use serde_json::json;

fn plugin(params: Vec<CustomParam>) -> Plugin {
    Plugin {
        id: "p".to_owned(),
        name: "TorBox".to_owned(),
        version: 3,
        installed: true,
        capabilities: vec![PluginType::Request],
        credential_type: Some(CredentialType::Token),
        credential: Some("c1".to_owned()),
        params,
        ..Default::default()
    }
}

fn param(name: &str, param: CustomParamTypes, required: bool) -> CustomParam {
    CustomParam {
        name: name.to_owned(),
        param,
        description: None,
        required,
    }
}

fn credential(id: &str, kind: CredentialType) -> Credential {
    Credential {
        id: id.to_owned(),
        name: format!("Key {id}"),
        source: "s".to_owned(),
        kind,
        login: None,
        password: None,
        settings: json!({}),
        user_ref: None,
        refresh_token: None,
        expires: None,
        refused: None,
        refused_reason: None,
    }
}

#[test]
fn parameters_typed_and_sent() {
    let mut form = ParamsForm::new(&plugin(vec![
        param(
            "Host",
            CustomParamTypes::Url(Some("https://a".into())),
            true,
        ),
        param("Limit", CustomParamTypes::UInteger(Some(4)), false),
        param("Ratio", CustomParamTypes::Float(None), false),
    ]));
    assert_eq!(form.fields[0].label(), "Host *");
    assert_eq!(form.fields[1].value, "4");
    assert!(form.is_valid());

    form.set("Host", " ");
    assert_eq!(form.fields[0].error(), Some("Required."));
    form.set("Host", "https://b");
    form.set("Limit", "-1");
    assert_eq!(form.fields[1].error(), Some("A whole number, 0 or more."));
    assert_eq!(form.update().map(|_| ()), None);
    form.set("Limit", "");
    form.set("Ratio", "0.5");
    let params = form.update().unwrap().params.unwrap();
    assert_eq!(
        params[0].param,
        CustomParamTypes::Url(Some("https://b".into()))
    );
    assert_eq!(params[1].param, CustomParamTypes::UInteger(None));
    assert_eq!(params[2].param, CustomParamTypes::Float(Some(0.5)));
}

#[test]
fn credentials_of_the_plugin_s_kind() {
    let credentials = [
        credential("c1", CredentialType::Token),
        credential("c2", CredentialType::Password),
        credential("c3", CredentialType::Token),
    ];
    let plugin = plugin(Vec::new());
    let ids: Vec<_> = credential_choices(&plugin, &credentials)
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(ids, ["c1", "c3"]);
    assert_eq!(
        credential_name(&plugin, &credentials).as_deref(),
        Some("Key c1")
    );
    let without = Plugin {
        credential_type: None,
        ..plugin
    };
    assert!(credential_choices(&without, &credentials).is_empty());
}

#[test]
fn changes_the_buttons_make() {
    assert_eq!(add_library("l").add_libraries, Some(vec!["l".to_owned()]));
    assert_eq!(
        remove_library("l").remove_libraries,
        Some(vec!["l".to_owned()])
    );
    assert_eq!(set_credential("c").credential.as_deref(), Some("c"));
    assert!(remove_credential().remove_credential);
    let install = install(&plugin(Vec::new()));
    assert_eq!(
        (install.path.as_str(), install.kind),
        ("p", PluginType::Request)
    );
}

#[test]
fn installed_plugins_first() {
    let file = Plugin {
        id: "plugin_x.wasm".to_owned(),
        name: "Alpha".to_owned(),
        installed: false,
        ..Default::default()
    };
    let plugins = [file, plugin(Vec::new())];
    let names: Vec<_> = sorted(&plugins).iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["TorBox", "Alpha"]);
}

#[test]
fn filtered_by_type() {
    let kinds_of = |name: &str, capabilities: Vec<PluginType>| Plugin {
        id: name.to_owned(),
        name: name.to_owned(),
        installed: true,
        capabilities,
        ..Default::default()
    };
    let plugins = [
        kinds_of("TorBox", vec![PluginType::Lookup, PluginType::Request]),
        kinds_of("TMDB", vec![PluginType::LookupMetadata]),
        kinds_of("Jackett", vec![PluginType::Lookup]),
    ];
    assert_eq!(
        kinds(&plugins),
        [
            (PluginType::LookupMetadata, 1),
            (PluginType::Lookup, 2),
            (PluginType::Request, 1),
        ]
    );
    let names = |kind: Option<&PluginType>| -> Vec<String> {
        of_kind(&plugins, kind)
            .iter()
            .map(|p| p.name.clone())
            .collect()
    };
    assert_eq!(names(None), ["Jackett", "TMDB", "TorBox"]);
    assert_eq!(names(Some(&PluginType::Lookup)), ["Jackett", "TorBox"]);
    assert_eq!(
        kind_filter_label(&plugins, Some(&PluginType::Lookup)),
        "Search (2)"
    );
    // A kind no plugin has any more: the filter shows them all.
    assert_eq!(chosen_kind(&plugins, Some(&PluginType::Provider)), None);
    assert_eq!(names(Some(&PluginType::Provider)), names(None));
    assert_eq!(
        kind_filter_label(&plugins, Some(&PluginType::Provider)),
        ALL_KINDS
    );
}

#[test]
fn repositories_on_github() {
    assert_eq!(
        repo_error("https://github.com/neckaros/plugin-torbox"),
        None
    );
    assert_eq!(repo_error(" http://github.com/a/b/ "), None);
    assert!(repo_error("https://github.com/neckaros").is_some());
    assert!(repo_error("https://gitlab.com/a/b").is_some());
    assert!(repo_error("").is_some());
}
