use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::component::{ActiveTheme as _, Sizable as _, button::Button, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{Auth, RequestSpec, collection::Item};

use crate::{request_tab::Origin, sidebar::Target, workspace::Workspace};

pub fn variable_names(spec: &RequestSpec) -> BTreeSet<String> {
    let mut payload = spec.clone();
    payload.description.clear();
    payload.settings.response_schemas.clear();
    let mut names = BTreeSet::new();
    if let Ok(value) = serde_json::to_value(payload) {
        collect_references(&value, &mut names);
    }
    names
}

fn collect_references(value: &serde_json::Value, names: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::String(text) => {
            names.extend(oxide_core::vars::references(text).map(|(_, _, name)| name.to_owned()));
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_references(item, names);
            }
        }
        serde_json::Value::Object(fields) => {
            for item in fields.values() {
                collect_references(item, names);
            }
        }
        _ => {}
    }
}

fn action_target(workspace: &Workspace, origin: &Origin, auth: &Auth) -> Option<Target> {
    let collection = workspace
        .collections
        .iter()
        .find(|c| c.id == origin.collection_id)?;
    let path = collection.find_request(&origin.request_id)?;
    if *auth != Auth::Inherit {
        return None;
    }
    let folder = collection.inherited_auth_source_path(&path[..path.len() - 1]);
    Some(if folder.is_empty() {
        Target::Collection {
            cid: collection.id.clone(),
        }
    } else {
        Target::Folder {
            cid: collection.id.clone(),
            path: folder.to_vec(),
        }
    })
}

pub fn render(workspace: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let theme = cx.theme().clone();
    let tab = workspace.active_tab().map(|tab| tab.read(cx));
    let origin = tab.and_then(|tab| tab.origin.as_ref());
    let collection = origin.and_then(|origin| {
        workspace
            .collections
            .iter()
            .find(|c| c.id == origin.collection_id)
    });
    let environment = workspace.active_environment();
    let mut effective = BTreeMap::new();
    if let Some(c) = collection {
        for var in c.variables.iter().filter(|v| v.enabled) {
            effective.insert(var.name.clone(), (var, format!("Collection · {}", c.name)));
        }
    }
    if let Some(env) = environment {
        for var in env.vars.iter().filter(|v| v.enabled) {
            effective.insert(
                var.name.clone(),
                (var, format!("Environment · {}", env.name)),
            );
        }
    }
    let spec = tab.and_then(|tab| tab.spec(cx).ok());
    let inherited = origin.and_then(|origin| collection?.effective_auth(&origin.request_id));
    let auth = spec.as_ref().map(|spec| &spec.auth);
    let target = origin.and_then(|origin| action_target(workspace, origin, auth?));
    let resolved_auth = match auth {
        Some(Auth::Inherit) => inherited.as_ref(),
        other => other,
    };
    let auth_text = match resolved_auth {
        Some(Auth::Bearer { .. }) => "Bearer token",
        Some(Auth::Basic { .. }) => "Basic auth",
        Some(Auth::ApiKey { .. }) => "API key",
        Some(Auth::OAuth2(_)) => "OAuth 2.0",
        _ => "No auth",
    };
    let source = match &target {
        Some(Target::Folder { path, .. }) => collection.and_then(|c| match c.item(path) {
            Some(Item::Folder(folder)) => Some(format!("Folder · {}", folder.name)),
            _ => None,
        }),
        Some(Target::Collection { .. }) => collection.map(|c| format!("Collection · {}", c.name)),
        _ => Some("Request".into()),
    };
    let mut names: BTreeSet<String> = effective.keys().cloned().collect();
    if let Some(mut spec) = spec {
        if spec.auth == Auth::Inherit {
            spec.auth = inherited.unwrap_or(Auth::None);
        }
        names.extend(variable_names(&spec));
    }
    let cid = collection.map(|c| c.id.clone());
    v_flex()
        .id("collection-inspector")
        .w(px(270.))
        .flex_none()
        .h_full()
        .min_h_0()
        .border_l_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .child(
            v_flex()
                .id("collection-inspector-scroll")
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .p_3()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Collection inspector"),
                )
                .child(
                    v_flex()
                        .p_2()
                        .gap_1()
                        .bg(theme.title_bar)
                        .rounded(crate::style::CONTROL_RADIUS)
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(source.unwrap_or_default()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(auth_text),
                        )
                        .when_some(target, |element, target| {
                            element.child(
                                Button::new("inspect-auth-source")
                                    .small()
                                    .label("Open auth settings")
                                    .on_click(cx.listener(move |workspace, _, window, cx| {
                                        crate::dialogs::item_settings(
                                            workspace,
                                            target.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Effective variables"),
                        )
                        .when_some(cid, |element, cid| {
                            element.child(
                                Button::new("inspect-vars")
                                    .small()
                                    .label("Edit collection")
                                    .on_click(cx.listener(move |workspace, _, window, cx| {
                                        crate::dialogs::collection_variables(
                                            workspace, &cid, window, cx,
                                        );
                                    })),
                            )
                        }),
                )
                .when(environment.is_some(), |element| {
                    element.child(
                        Button::new("inspect-environment")
                            .small()
                            .label("Edit environment")
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                crate::dialogs::environments(workspace, window, cx)
                            })),
                    )
                })
                .when(names.is_empty(), |element| {
                    element.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("No variables in this context."),
                    )
                })
                .children(names.into_iter().map(|name| {
                    let (value, source, color) = match effective.get(&name) {
                        Some((var, source)) if var.secret => {
                            ("••••••••".into(), source.clone(), theme.foreground)
                        }
                        Some((var, source)) => {
                            (var.value.clone(), source.clone(), theme.foreground)
                        }
                        None => (
                            "Unresolved".into(),
                            "Collection or environment value required".into(),
                            theme.danger,
                        ),
                    };
                    v_flex()
                        .py_2()
                        .gap_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name),
                        )
                        .child(div().text_xs().text_color(color).truncate().child(value))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(source),
                        )
                })),
        )
}
