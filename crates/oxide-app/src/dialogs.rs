//! Modal dialogs: confirm, name prompt, save, move, environments, import.
//!
//! Dialogs with state are small views (`Render`) placed inside a dialog, so
//! they re-render on their own changes.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    select::{Select, SelectState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::{Collection, EnvVar, Environment, Item};
use oxide_core::postman::{Export, ImportNote};
use oxide_core::{Auth, RequestSpec};

use crate::request_tab::RequestTab;
use crate::sidebar::Target;
use crate::workspace::{Destination, Workspace};

type Callback<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

fn footer(
    cancel: impl Fn(&mut Window, &mut App) + 'static,
    ok_label: &'static str,
    danger: bool,
    ok: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let ok_button = Button::new("dialog-ok").small().label(ok_label);
    let ok_button = if danger {
        ok_button.danger()
    } else {
        ok_button.primary()
    };
    h_flex()
        .justify_end()
        .gap_2()
        .pt_2()
        .child(
            Button::new("dialog-cancel")
                .small()
                .ghost()
                .label("Cancel")
                .on_click(move |_, window, cx| cancel(window, cx)),
        )
        .child(ok_button.on_click(move |_, window, cx| ok(window, cx)))
}

fn close(window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
}

/// A yes/no question; `on_ok` runs after the dialog closes.
pub fn confirm(
    window: &mut Window,
    cx: &mut App,
    title: String,
    detail: String,
    ok_label: &'static str,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_ok = Rc::new(on_ok);
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_ok = on_ok.clone();
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail.clone()),
            )
            .footer(footer(close, ok_label, true, move |window, cx| {
                close(window, cx);
                on_ok(window, cx);
            }))
    });
}

/// Asks for a name. Empty names are not accepted.
pub fn prompt_name(
    window: &mut Window,
    cx: &mut App,
    title: &'static str,
    initial: &str,
    ok_label: &'static str,
    on_ok: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.to_string()));
    input.update(cx, |s, cx| {
        s.focus(window, cx);
        s.select_all(window, cx);
    });
    let on_ok: Callback<String> = Rc::new(on_ok);
    let submit = {
        let input = input.clone();
        let on_ok = on_ok.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let name = input.read(cx).value().trim().to_string();
            if name.is_empty() {
                return;
            }
            close(window, cx);
            on_ok(name, window, cx);
        })
    };
    let enter = submit.clone();
    let sub = window.subscribe(&input, cx, move |_, ev: &InputEvent, window, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            enter(window, cx);
        }
    });
    let sub = Rc::new(sub);
    window.open_dialog(cx, move |dialog, _, _| {
        let _keep = sub.clone();
        let submit = submit.clone();
        dialog
            .title(title)
            .w(px(380.))
            .child(Input::new(&input).small())
            .footer(footer(close, ok_label, false, move |window, cx| {
                submit(window, cx)
            }))
    });
}

// ---- save ----------------------------------------------------------------

struct SaveForm {
    workspace: WeakEntity<Workspace>,
    tab: Entity<RequestTab>,
    spec: RequestSpec,
    name: Entity<InputState>,
    collection: Entity<SelectState<Vec<SharedString>>>,
    collection_ids: Vec<Option<String>>,
    new_collection: Entity<InputState>,
}

const NEW_COLLECTION: &str = "New collection…";

impl SaveForm {
    fn selected(&self, cx: &App) -> usize {
        self.collection
            .read(cx)
            .selected_index(cx)
            .map(|ix| ix.row)
            .unwrap_or(0)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        let cid = self
            .collection_ids
            .get(self.selected(cx))
            .cloned()
            .flatten();
        let new_name = self.new_collection.read(cx).value().trim().to_string();
        let (tab, spec) = (self.tab.clone(), self.spec.clone());
        close(window, cx);
        self.workspace
            .update(cx, |ws, cx| {
                let dest = match cid {
                    Some(id) => Destination::Existing(id),
                    None => Destination::New(new_name),
                };
                ws.save_new_request(tab, spec, name, dest, window, cx)
            })
            .ok();
    }
}

impl Render for SaveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let new = self
            .collection_ids
            .get(self.selected(cx))
            .is_some_and(Option::is_none);
        let label = |t: &'static str| div().w(px(90.)).text_sm().text_color(muted).child(t);
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(label("Name"))
                    .child(div().flex_1().child(Input::new(&self.name).small())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(label("Collection"))
                    .child(div().flex_1().child(Select::new(&self.collection).small())),
            )
            .when(new, |el| {
                el.child(
                    h_flex().gap_2().child(label("New name")).child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.new_collection).small()),
                    ),
                )
            })
            .child(footer(close, "Save", false, {
                let this = cx.entity().downgrade();
                move |window, cx| {
                    this.update(cx, |f, cx| f.save(window, cx)).ok();
                }
            }))
    }
}

fn default_name(spec: &RequestSpec) -> String {
    let url = spec.url.split(['?', '#']).next().unwrap_or("");
    let last = url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && !s.contains("://") && !s.contains('.'))
        .unwrap_or("");
    if last.is_empty() {
        format!("{} request", spec.method.as_str())
    } else {
        format!("{} {last}", spec.method.as_str())
    }
}

pub fn save_request(
    ws: &mut Workspace,
    tab: Entity<RequestTab>,
    spec: RequestSpec,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let current = tab.read(cx).name.to_string();
    let initial = if current == "Untitled" {
        default_name(&spec)
    } else {
        current
    };
    let mut items: Vec<SharedString> = ws
        .collections
        .iter()
        .map(|c| c.name.clone().into())
        .collect();
    let mut ids: Vec<Option<String>> = ws.collections.iter().map(|c| Some(c.id.clone())).collect();
    items.push(NEW_COLLECTION.into());
    ids.push(None);
    // Preselect the collection of the active tab's origin, else the first.
    let workspace = cx.entity().downgrade();
    let form = cx.new(|cx| {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let collection = cx.new(|cx| SelectState::new(items, Some(IndexPath::new(0)), window, cx));
        let new_collection =
            cx.new(|cx| InputState::new(window, cx).default_value("My Collection"));
        cx.observe(&collection, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &name,
            window,
            |this: &mut SaveForm, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save(window, cx);
                }
            },
        )
        .detach();
        name.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        SaveForm {
            workspace,
            tab,
            spec,
            name,
            collection,
            collection_ids: ids,
            new_collection,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("Save request").w(px(460.)).child(form.clone())
    });
}

// ---- move ------------------------------------------------------------------

struct MoveForm {
    workspace: WeakEntity<Workspace>,
    target: Target,
    select: Entity<SelectState<Vec<SharedString>>>,
    destinations: Vec<(String, Vec<usize>)>,
}

impl Render for MoveForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        v_flex()
            .gap_2()
            .child(Select::new(&self.select).small().menu_width(px(420.)))
            .child(footer(close, "Move", false, move |window, cx| {
                this.update(cx, |f, cx| {
                    let ix = f
                        .select
                        .read(cx)
                        .selected_index(cx)
                        .map(|i| i.row)
                        .unwrap_or(0);
                    let Some((cid, path)) = f.destinations.get(ix).cloned() else {
                        return;
                    };
                    let target = f.target.clone();
                    close(window, cx);
                    f.workspace
                        .update(cx, |ws, cx| ws.move_to(&target, &cid, &path, window, cx))
                        .ok();
                })
                .ok();
            }))
    }
}

pub fn move_item(
    ws: &mut Workspace,
    target: Target,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // Every collection root and folder, except the item itself and its subtree.
    let mut labels = Vec::new();
    let mut destinations = Vec::new();
    fn folders(
        c: &Collection,
        items: &[Item],
        path: &mut Vec<usize>,
        prefix: &str,
        skip: &Target,
        out: &mut Vec<(String, Vec<usize>, String)>,
    ) {
        for (ix, item) in items.iter().enumerate() {
            path.push(ix);
            if let Item::Folder(f) = item {
                let is_self = skip.cid() == c.id
                    && matches!(skip, Target::Folder { path: p, .. } if path.starts_with(p));
                if !is_self {
                    let label = format!("{prefix} / {}", f.name);
                    out.push((c.id.clone(), path.clone(), label.clone()));
                    folders(c, &f.items, path, &label, skip, out);
                }
            }
            path.pop();
        }
    }
    let mut all = Vec::new();
    for c in &ws.collections {
        all.push((c.id.clone(), Vec::new(), c.name.clone()));
        folders(c, &c.items, &mut Vec::new(), &c.name, &target, &mut all);
    }
    for (cid, path, label) in all {
        labels.push(SharedString::from(label));
        destinations.push((cid, path));
    }
    if destinations.is_empty() {
        return;
    }
    let workspace = cx.entity().downgrade();
    let form = cx.new(|cx| MoveForm {
        workspace,
        target,
        select: cx.new(|cx| SelectState::new(labels, Some(IndexPath::new(0)), window, cx)),
        destinations,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("Move to").w(px(480.)).child(form.clone())
    });
}

// ---- environments ------------------------------------------------------------

struct VarRow {
    name: Entity<InputState>,
    value: Entity<InputState>,
    secret: bool,
    enabled: bool,
}

struct EnvEditor {
    workspace: WeakEntity<Workspace>,
    /// Editing one collection's variables instead of the environments.
    in_collection: bool,
    envs: Vec<Environment>,
    deleted: Vec<Environment>,
    selected: Option<usize>,
    name: Entity<InputState>,
    rows: Vec<VarRow>,
}

impl EnvEditor {
    fn row(var: &EnvVar, window: &mut Window, cx: &mut Context<Self>) -> VarRow {
        VarRow {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("name")
                    .default_value(var.name.clone())
            }),
            value: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("value")
                    .masked(var.secret)
                    .default_value(var.value.clone())
            }),
            secret: var.secret,
            enabled: var.enabled,
        }
    }

    fn values(&self, cx: &App) -> Vec<EnvVar> {
        self.rows
            .iter()
            .filter_map(|row| {
                let name = row.name.read(cx).value().trim().to_owned();
                (!name.is_empty()).then(|| EnvVar {
                    name,
                    value: row.value.read(cx).value().to_string(),
                    secret: row.secret,
                    enabled: row.enabled,
                })
            })
            .collect()
    }

    /// Writes the editor fields back into the selected environment.
    fn commit(&mut self, cx: &App) {
        let Some(ix) = self.selected else { return };
        let vars = self.values(cx);
        let Some(env) = self.envs.get_mut(ix) else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_string();
        if !name.is_empty() {
            env.name = name;
        }
        env.vars = vars;
    }

    fn select(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.commit(cx);
        self.selected = ix.filter(|ix| *ix < self.envs.len());
        let (name, vars) = match self.selected {
            Some(ix) => (self.envs[ix].name.clone(), self.envs[ix].vars.clone()),
            None => (String::new(), Vec::new()),
        };
        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.rows = vars.iter().map(|v| Self::row(v, window, cx)).collect();
        self.rows.push(Self::row(&EnvVar::new("", ""), window, cx));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit(cx);
        // Names must be unique: they identify environments in the selector.
        let mut seen = std::collections::HashSet::new();
        for e in &mut self.envs {
            let base = e.name.clone();
            let mut n = 2;
            while !seen.insert(e.name.to_lowercase()) {
                e.name = format!("{base} {n}");
                n += 1;
            }
        }
        let (envs, deleted) = (self.envs.clone(), self.deleted.clone());
        close(window, cx);
        self.workspace
            .update(cx, |ws, cx| {
                ws.apply_environments(envs, deleted, window, cx)
            })
            .ok();
    }
}

impl Render for EnvEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        let in_collection = self.in_collection;
        let list = v_flex()
            .when(in_collection, |el| el.hidden())
            .w(px(170.))
            .flex_none()
            .gap_1()
            .pr_2()
            .border_r_1()
            .border_color(theme.border)
            .children(self.envs.iter().enumerate().map(|(ix, e)| {
                let selected = self.selected == Some(ix);
                div()
                    .id(("env", ix))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(theme.accent).text_color(theme.accent_foreground)
                    })
                    .when(!selected, |el| el.hover(|s| s.bg(theme.secondary_hover)))
                    .child(e.name.clone())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select(Some(ix), window, cx)),
                    )
            }))
            .child(
                Button::new("add-env")
                    .ghost()
                    .xsmall()
                    .label("+ New environment")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.commit(cx);
                        let n = this.envs.len() + 1;
                        this.envs.push(Environment::new(format!("Environment {n}")));
                        let ix = this.envs.len() - 1;
                        this.select(Some(ix), window, cx);
                    })),
            );

        let editor = match self.selected {
            None => div()
                .flex_1()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Create an environment such as Development, Staging or Production. Use its variables as {{name}} in URLs, headers, auth and bodies.")
                .into_any_element(),
            Some(_) => v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .when(in_collection, |el| {
                    el.child(div().text_sm().text_color(theme.muted_foreground).child(
                        "These variables apply to every request in this collection. \
                         The active environment's variables take precedence.",
                    ))
                })
                .child(
                    h_flex()
                        .when(in_collection, |el| el.hidden())
                        .gap_2()
                        .child(div().text_sm().text_color(theme.muted_foreground).child("Name"))
                        .child(div().w(px(220.)).child(Input::new(&self.name).small()))
                        .child(div().flex_1())
                        .child(
                            Button::new("export-env")
                                .ghost()
                                .xsmall()
                                .label("Export…")
                                .tooltip("Export this environment as a Postman environment (without secret values)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit(cx);
                                    let Some(env) = this.selected.and_then(|ix| this.envs.get(ix)) else {
                                        return;
                                    };
                                    let export = oxide_core::postman::export_environment(env);
                                    open_export(
                                        this.workspace.clone(),
                                        "Export environment",
                                        format!("environment \"{}\"", env.name),
                                        export_file_name(&env.name, "postman_environment.json"),
                                        export,
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("delete-env")
                                .ghost()
                                .xsmall()
                                .label("Delete environment")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(ix) = this.selected {
                                        this.selected = None;
                                        let env = this.envs.remove(ix);
                                        this.deleted.push(env);
                                        let next = (!this.envs.is_empty()).then_some(ix.min(this.envs.len().saturating_sub(1)));
                                        this.select(next, window, cx);
                                    }
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(div().w(px(150.)).child("Variable"))
                        .child(div().flex_1().child("Value"))
                        .child(div().w(px(130.)).child("")),
                )
                .child(
                    v_flex()
                        .id("env-rows")
                        .gap_1()
                        .max_h(px(320.))
                        .overflow_y_scrollbar()
                        .children(self.rows.iter().enumerate().map(|(ix, r)| {
                            h_flex()
                                .gap_2()
                                .child(div().w(px(150.)).child(Input::new(&r.name).xsmall()))
                                .child(div().flex_1().child(Input::new(&r.value).xsmall()))
                                .child(
                                    Checkbox::new(("secret", ix))
                                        .label("Secret")
                                        .checked(r.secret)
                                        .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                            if let Some(r) = this.rows.get_mut(ix) {
                                                r.secret = *checked;
                                                let masked = *checked;
                                                r.value.update(cx, |s, cx| s.set_masked(masked, window, cx));
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Checkbox::new(("enabled", ix))
                                        .label("On")
                                        .checked(r.enabled)
                                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                            if let Some(r) = this.rows.get_mut(ix) {
                                                r.enabled = *checked;
                                            }
                                            cx.notify();
                                        })),
                                )
                        })),
                )
                .child(
                    h_flex().child(
                        Button::new("add-var")
                            .ghost()
                            .xsmall()
                            .label("+ Variable")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let row = EnvEditor::row(&EnvVar::new("", ""), window, cx);
                                this.rows.push(row);
                                cx.notify();
                            })),
                    ),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).child(
                    "Secret values are stored in the OS credential store, not in files, \
                     and never reach logs or history.",
                ))
                .into_any_element(),
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .when(!in_collection, |element| {
                        element.min_h(px(260.)).child(list)
                    })
                    .child(editor),
            )
            .when(!in_collection, |element| {
                element.child(footer(close, "Save", false, move |window, cx| {
                    this.update(cx, |e, cx| e.save(window, cx)).ok();
                }))
            })
    }
}

pub fn environments(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let envs = ws.environments.clone();
    let start = ws
        .active_env
        .as_ref()
        .and_then(|id| envs.iter().position(|e| &e.id == id))
        .or((!envs.is_empty()).then_some(0));
    let workspace = cx.entity().downgrade();
    let editor = cx.new(|cx| {
        let mut e = EnvEditor {
            workspace,
            in_collection: false,
            envs,
            deleted: Vec::new(),
            selected: None,
            name: cx.new(|cx| InputState::new(window, cx)),
            rows: Vec::new(),
        };
        e.select(start, window, cx);
        e
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Environments")
            .w(px(820.))
            .child(editor.clone())
    });
}

pub fn collection_variables(
    ws: &Workspace,
    cid: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    item_settings_page(
        ws,
        Target::Collection {
            cid: cid.to_owned(),
        },
        SettingsPage::Variables,
        window,
        cx,
    );
}

// ---- collection and folder settings ----------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Authentication,
    Variables,
    Documentation,
}

struct SettingsForm {
    workspace: WeakEntity<Workspace>,
    target: Target,
    auth: Entity<crate::auth_editor::AuthEditor>,
    description: Entity<EditorState>,
    variables: Option<Entity<EnvEditor>>,
    page: SettingsPage,
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let height = (window.viewport_size().height - px(208.)).clamp(px(200.), px(480.));
        let with_vars = self.variables.is_some();
        let index = match self.page {
            SettingsPage::Authentication => 0,
            SettingsPage::Variables => 1,
            SettingsPage::Documentation => {
                if with_vars {
                    2
                } else {
                    1
                }
            }
        };
        let page = match self.page {
            SettingsPage::Authentication => self.auth.clone().into_any_element(),
            SettingsPage::Variables => div()
                .id("collection-variable-page")
                .h_full()
                .overflow_y_scroll()
                .p_3()
                .children(self.variables.clone())
                .into_any_element(),
            SettingsPage::Documentation => {
                Editor::new(&self.description).h_full().into_any_element()
            }
        };
        v_flex()
            .gap_2()
            .child(
                TabBar::new("collection-settings-page")
                    .underline()
                    .small()
                    .selected_index(index)
                    .child(Tab::new().label("Authentication"))
                    .when(with_vars, |bar| bar.child(Tab::new().label("Variables")))
                    .child(Tab::new().label("Documentation"))
                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                        this.page = match *index {
                            0 => SettingsPage::Authentication,
                            1 if this.variables.is_some() => SettingsPage::Variables,
                            _ => SettingsPage::Documentation,
                        };
                        cx.notify();
                    })),
            )
            .child(div().h(height).min_h_0().child(page))
            .child(footer(close, "Save", false, move |window, cx| {
                this.update(cx, |f, cx| {
                    let auth = f.auth.read(cx).auth(cx);
                    let description = f.description.read(cx).value().to_string();
                    let vars = f
                        .variables
                        .as_ref()
                        .map(|editor| editor.read(cx).values(cx));
                    let target = f.target.clone();
                    close(window, cx);
                    f.workspace
                        .update(cx, |ws, cx| {
                            ws.apply_item_settings(&target, auth, description, vars, window, cx)
                        })
                        .ok();
                })
                .ok();
            }))
    }
}

/// Auth and documentation of a collection or folder.
pub fn item_settings(
    ws: &Workspace,
    target: Target,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    item_settings_page(ws, target, SettingsPage::Authentication, window, cx);
}

fn item_settings_page(
    ws: &Workspace,
    target: Target,
    page: SettingsPage,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(c) = ws.collections.iter().find(|c| c.id == target.cid()) else {
        return;
    };
    let (title, auth, description, hint) = match &target {
        Target::Collection { .. } => (
            format!("Collection settings · {}", c.name),
            c.auth.clone(),
            c.description.clone(),
            None,
        ),
        Target::Folder { path, .. } => match c.item(path) {
            Some(Item::Folder(f)) => {
                let parent = &path[..path.len() - 1];
                let source = c.inherited_auth_source(parent);
                let hint = match c.inherited_auth(parent) {
                    Auth::None | Auth::Inherit => {
                        format!("Inherits from {source}, which has no auth.")
                    }
                    a => format!("Uses {} from {source}.", a.label()),
                };
                (
                    format!("Folder settings · {}", f.name),
                    f.auth.clone(),
                    f.description.clone(),
                    Some(hint),
                )
            }
            _ => return,
        },
        Target::Request { .. } => return,
    };
    let services = ws.services.clone();
    let workspace = cx.weak_entity();
    let variables = matches!(target, Target::Collection { .. }).then(|| {
        let pseudo = Environment {
            id: c.id.clone(),
            name: c.name.clone(),
            vars: c.variables.clone(),
        };
        cx.new(|cx| {
            let mut editor = EnvEditor {
                workspace: workspace.clone(),
                in_collection: true,
                envs: vec![pseudo],
                deleted: Vec::new(),
                selected: None,
                name: cx.new(|cx| InputState::new(window, cx)),
                rows: Vec::new(),
            };
            editor.select(Some(0), window, cx);
            editor
        })
    });
    let cid = c.id.clone();
    let ws_weak = workspace.clone();
    let draft = variables.clone();
    let vars: crate::auth_editor::VarsFn = Rc::new(move |cx: &App| {
        let Some(workspace) = ws_weak.upgrade() else {
            return Default::default();
        };
        let ws = workspace.read(cx);
        let active = ws.active_environment();
        let Some(editor) = draft.as_ref() else {
            let collection = ws.collections.iter().find(|c| c.id == cid);
            return oxide_core::collection::layered_variables(collection, active);
        };
        let mut result = oxide_core::Variables::new();
        let collection_values = editor.read(cx).values(cx);
        for var in collection_values
            .iter()
            .chain(active.into_iter().flat_map(|env| &env.vars))
            .filter(|var| var.enabled)
        {
            if var.secret {
                result.set_secret(&var.name, &var.value);
            } else {
                result.set(&var.name, &var.value);
            }
        }
        result
    });
    let is_folder = hint.is_some();
    let form = cx.new(|cx| {
        let auth_editor = cx.new(|cx| {
            let mut e = crate::auth_editor::AuthEditor::new(services, is_folder, window, cx);
            e.set_vars(vars);
            e.set_inherit_hint(hint, cx);
            e.load(&auth, window, cx);
            e
        });
        let description_editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx)
                .language("plaintext")
                .placeholder("What this collection or folder is for, how to log in, …");
            e.set_value(description, window, cx);
            e
        });
        cx.observe(&description_editor, |_, _, cx| cx.notify())
            .detach();
        cx.observe(&auth_editor, |_, _, cx| cx.notify()).detach();
        SettingsForm {
            workspace,
            target,
            auth: auth_editor,
            description: description_editor,
            variables,
            page,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(720.)).child(form.clone())
    });
}

// ---- import ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportKind {
    File,
    Curl,
}

struct ImportForm {
    workspace: WeakEntity<Workspace>,
    kind: ImportKind,
    path: Entity<InputState>,
    curl: Entity<EditorState>,
    error: Option<SharedString>,
    busy: bool,
}

/// Postman exports are small; anything this large is not one.
const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

enum Imported {
    Collection(Box<oxide_core::postman::CollectionImport>),
    Environment(Environment),
}

fn import_file(path: PathBuf) -> Result<Imported, String> {
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(format!(
            "{} is larger than {} MB",
            path.display(),
            MAX_IMPORT_BYTES / 1024 / 1024
        ));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let openapi = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
        || serde_json::from_str::<serde_json::Value>(&text)
            .is_ok_and(|value| value.get("openapi").is_some());
    if openapi {
        return oxide_core::openapi::import(&text)
            .map(|result| Imported::Collection(Box::new(result)));
    }
    use oxide_core::postman::{PostmanError, import_collection, import_environment};
    match import_collection(&text) {
        Ok(c) => Ok(Imported::Collection(Box::new(c))),
        Err(PostmanError::NotACollection) => import_environment(&text)
            .map(Imported::Environment)
            .map_err(|_| {
                "This file is neither a Postman collection (v2.0/v2.1) nor a Postman environment."
                    .into()
            }),
        Err(e) => Err(e.to_string()),
    }
}

impl ImportForm {
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(p) = paths.first() {
                        let p = p.display().to_string();
                        this.path.update(cx, |s, cx| s.set_value(p, window, cx));
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => {
                    this.error = Some(
                        format!(
                            "The file picker is not available ({e}). Enter the file path instead."
                        )
                        .into(),
                    );
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        match self.kind {
            ImportKind::Curl => {
                let text = self.curl.read(cx).value().to_string();
                match oxide_core::curl::import(&text) {
                    Ok(imp) => {
                        close(window, cx);
                        self.workspace
                            .update(cx, |ws, cx| {
                                let name = format!(
                                    "{} {}",
                                    imp.spec.method.as_str(),
                                    short_url(&imp.spec.url)
                                );
                                ws.open_request(&name, &imp.spec, None, window, cx);
                                if !imp.warnings.is_empty() {
                                    ws.notify_lines(
                                        "cURL imported with notes",
                                        &imp.warnings,
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .ok();
                    }
                    Err(e) => {
                        self.error = Some(e.to_string().into());
                        cx.notify();
                    }
                }
            }
            ImportKind::File => {
                let raw = self.path.read(cx).value().trim().to_string();
                if raw.is_empty() {
                    self.error = Some("Choose a file first.".into());
                    cx.notify();
                    return;
                }
                let path = expand_home(&raw);
                self.busy = true;
                cx.notify();
                let task = cx.background_spawn(async move { import_file(path) });
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        match result {
                            Ok(imported) => {
                                close(window, cx);
                                let workspace = this.workspace.clone();
                                window.defer(cx, move |window, cx| {
                                    workspace
                                        .update(cx, |ws, cx| {
                                            preview_import(
                                                ws,
                                                vec![imported],
                                                Vec::new(),
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                });
                            }
                            Err(e) => {
                                this.error = Some(e.into());
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }
}

fn expand_home(raw: &str) -> PathBuf {
    match raw.strip_prefix("~/") {
        Some(rest) => dirs_home()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(raw)),
        None => PathBuf::from(raw),
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn short_url(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    path.split('?').next().unwrap_or(path).to_string()
}

/// Adds an import to the workspace; returns a summary line and report lines.
fn apply_import(
    ws: &mut Workspace,
    imported: Imported,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> (String, Vec<String>) {
    match imported {
        Imported::Collection(imp) => {
            let name = imp.collection.name.clone();
            let count = imp.collection.request_count();
            ws.add_collection(imp.collection, window, cx);
            let lines = report_lines(&imp.notes)
                .into_iter()
                .map(|l| format!("{name} · {l}"))
                .collect();
            (
                format!("Collection \"{name}\" with {count} request(s)"),
                lines,
            )
        }
        Imported::Environment(env) => {
            let name = env.name.clone();
            let n = env.vars.len();
            let secrets = env.vars.iter().filter(|v| v.secret).count();
            let mut envs = ws.environments.clone();
            envs.push(env);
            ws.apply_environments(envs, Vec::new(), window, cx);
            (
                format!("Environment \"{name}\" with {n} variable(s), {secrets} secret"),
                Vec::new(),
            )
        }
    }
}

/// Imports files dropped on the window (or picked): every file that is a
/// Postman collection or environment; the rest are listed.
pub fn import_paths(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Workspace>) {
    if paths.is_empty() {
        return;
    }
    let task = cx.background_spawn(async move {
        let mut out = Vec::new();
        for path in paths {
            if path.is_dir() {
                // A dropped folder: its .json files, not recursive.
                let mut inner: Vec<PathBuf> = std::fs::read_dir(&path)
                    .map(|rd| {
                        rd.filter_map(|e| e.ok().map(|e| e.path()))
                            .filter(|p| {
                                p.is_file()
                                    && p.extension().and_then(|x| x.to_str()).is_some_and(|ext| {
                                        ["json", "yaml", "yml"]
                                            .iter()
                                            .any(|kind| ext.eq_ignore_ascii_case(kind))
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                inner.sort();
                if inner.is_empty() {
                    out.push((
                        path,
                        Err("folder without .json, .yaml or .yml files".to_string()),
                    ));
                }
                for p in inner {
                    let r = import_file(p.clone());
                    out.push((p, r));
                }
            } else {
                let r = import_file(path.clone());
                out.push((path, r));
            }
        }
        out
    });
    cx.spawn_in(window, async move |this, cx| {
        let results = task.await;
        this.update_in(cx, |ws, window, cx| {
            let mut imports = Vec::new();
            let mut lines = Vec::new();
            for (path, result) in results {
                let file = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                match result {
                    Ok(imported) => imports.push(imported),
                    Err(e) => lines.push(format!("{file}: not imported ({e})")),
                }
            }
            preview_import(ws, imports, lines, window, cx);
        })
        .ok();
    })
    .detach();
}

/// Parse and review every import before any data is written.
fn preview_import(
    ws: &Workspace,
    mut imports: Vec<Imported>,
    mut notes: Vec<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if imports.is_empty() {
        report(
            window,
            cx,
            "Import preview",
            "No files are ready to import.".into(),
            notes,
        );
        return;
    }
    let mut collection_names: Vec<_> = ws.collections.iter().map(|c| c.name.clone()).collect();
    let mut environment_names: Vec<_> = ws.environments.iter().map(|e| e.name.clone()).collect();
    for item in &mut imports {
        let (name, names) = match item {
            Imported::Collection(item) => (&mut item.collection.name, &mut collection_names),
            Imported::Environment(item) => (&mut item.name, &mut environment_names),
        };
        let copy = oxide_core::postman::import_copy_name(name, names.iter().map(String::as_str));
        if copy != *name {
            notes.push(format!("{name} already exists. Importing as {copy}."));
            *name = copy;
        }
        names.push(name.clone());
    }
    let pending_environments: Vec<_> = imports
        .iter()
        .filter_map(|item| match item {
            Imported::Environment(env) => Some(env),
            _ => None,
        })
        .collect();
    let collections = imports
        .iter()
        .filter(|item| matches!(item, Imported::Collection(_)))
        .count();
    let environments = imports.len() - collections;
    let mut requests = 0;
    for item in &imports {
        let Imported::Collection(imported) = item else {
            continue;
        };
        let collection = &imported.collection;
        let vars =
            oxide_core::collection::layered_variables(Some(collection), ws.active_environment());
        requests += collection.request_count();
        notes.extend(
            report_lines(&imported.notes)
                .into_iter()
                .map(|line| format!("{} · {line}", collection.name)),
        );
        let mut missing = std::collections::BTreeSet::new();
        collection.for_each_request(|_, request| {
            let mut spec = request.spec.clone();
            if let Some(auth) = collection.effective_auth(&request.id) {
                spec.auth = auth;
            }
            missing.extend(
                crate::inspector::variable_names(&spec)
                    .into_iter()
                    .filter(|name| vars.get(name).is_none()),
            );
        });
        if !missing.is_empty() {
            for environment in &pending_environments {
                let supplied =
                    oxide_core::collection::layered_variables(Some(collection), Some(environment));
                let available: Vec<_> = missing
                    .iter()
                    .filter(|name| supplied.get(name).is_some())
                    .cloned()
                    .collect();
                if !available.is_empty() {
                    notes.push(format!(
                        "{} · Select imported environment {} to use: {}",
                        collection.name,
                        environment.name,
                        available.join(", ")
                    ));
                }
            }
            notes.push(format!(
                "{} · Missing values in the active environment and collection: {}",
                collection.name,
                missing.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    let summary =
        format!("{collections} collections · {requests} requests · {environments} environments");
    let pending = std::rc::Rc::new(std::cell::RefCell::new(Some(imports)));
    let workspace = cx.weak_entity();
    window.open_dialog(cx, move |dialog, _, cx| {
        let pending = pending.clone();
        let workspace = workspace.clone();
        let muted = cx.theme().muted_foreground;
        dialog.title("Import preview").w(px(620.)).child(
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(summary.clone()),
                )
                .child(
                    v_flex()
                        .id("import-preview-notes")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .children(notes.iter().cloned().map(|line| div().child(line))),
                )
                .child(footer(close, "Import", false, move |window, cx| {
                    let Some(imports) = pending.borrow_mut().take() else {
                        return;
                    };
                    close(window, cx);
                    workspace
                        .update(cx, |ws, cx| {
                            for imported in imports {
                                apply_import(ws, imported, window, cx);
                            }
                            ws.toast("Import added to the workspace", window, cx);
                        })
                        .ok();
                })),
        )
    });
}

/// The full import report, in a dialog the user dismisses.
fn report(
    window: &mut Window,
    cx: &mut App,
    title: &'static str,
    summary: String,
    lines: Vec<String>,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        dialog.title(title).w(px(640.)).child(
            v_flex()
                .gap_2()
                .child(div().text_sm().child(summary.clone()))
                .child(
                    v_flex()
                        .id("import-report")
                        .max_h(px(360.))
                        .overflow_y_scrollbar()
                        .gap_0p5()
                        .text_xs()
                        .text_color(muted)
                        .children(lines.iter().map(|l| div().child(l.clone()))),
                )
                .child(
                    h_flex().justify_end().child(
                        Button::new("report-ok")
                            .small()
                            .primary()
                            .label("OK")
                            .on_click(|_, window, cx| close(window, cx)),
                    ),
                ),
        )
    });
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        v_flex()
            .gap_3()
            .child(
                TabBar::new("import-kind")
                    .segmented()
                    .xsmall()
                    .selected_index(if self.kind == ImportKind::File { 0 } else { 1 })
                    .child(Tab::new().label("Collection or specification"))
                    .child(Tab::new().label("cURL command"))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.kind = if *ix == 0 {
                            ImportKind::File
                        } else {
                            ImportKind::Curl
                        };
                        this.error = None;
                        cx.notify();
                    })),
            )
            .child(match self.kind {
                ImportKind::File => v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.path).small()))
                            .child(Button::new("browse").small().label("Browse…").on_click(
                                cx.listener(|this, _, window, cx| this.browse(window, cx)),
                            )),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Postman collection or environment (JSON) and OpenAPI 3 (JSON or YAML). \
                         Review compatibility notes before importing. Tip: you can also drop \
                         one or more files (or a folder) anywhere on the window.",
                    ))
                    .into_any_element(),
                ImportKind::Curl => {
                    v_flex()
                        .gap_2()
                        .child(div().h(px(160.)).child(Editor::new(&self.curl).h_full()))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            "Opens in a new tab. Unsupported flags are listed after import.",
                        ))
                        .into_any_element()
                }
            })
            .when_some(self.error.clone(), |el, e| {
                el.child(div().text_sm().text_color(theme.danger).child(e))
            })
            .child(footer(
                close,
                if self.busy {
                    "Reading…"
                } else if self.kind == ImportKind::File {
                    "Preview"
                } else {
                    "Import"
                },
                false,
                move |window, cx| {
                    this.update(cx, |f, cx| {
                        if !f.busy {
                            f.run(window, cx);
                        }
                    })
                    .ok();
                },
            ))
    }
}

pub fn import(_ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let workspace = cx.entity().downgrade();
    let form = cx.new(|cx| {
        let curl = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .placeholder("curl -X POST https://api.example.com/v1/orders -H 'Content-Type: application/json' -d '{\"qty\": 1}'")
        });
        // A multi-line editor inside a dialog does not repaint the dialog on
        // its own; re-render the form whenever the editor changes.
        cx.observe(&curl, |_, _, cx| cx.notify()).detach();
        ImportForm {
            workspace,
            kind: ImportKind::File,
            path: cx.new(|cx| InputState::new(window, cx).placeholder("Path to a .json, .yaml or .yml file")),
            curl,
            error: None,
            busy: false,
        }
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title("Import").w(px(620.)).child(form.clone())
    });
}

fn report_lines(notes: &[ImportNote]) -> Vec<String> {
    notes
        .iter()
        .map(|n| {
            let at = if n.location.is_empty() {
                "Collection"
            } else {
                n.location.as_str()
            };
            format!("{at}: {}", n.message)
        })
        .collect()
}

// ---- export ------------------------------------------------------------------

struct ExportForm {
    workspace: WeakEntity<Workspace>,
    /// What is exported, for messages ("collection \"Shop\"").
    what: String,
    export: Export,
    /// Rebuilds the export with or without saved examples (collections and folders).
    examples: Option<ExamplesOption>,
    path: Entity<InputState>,
    error: Option<SharedString>,
    /// The file exists and the user has been told; the next click replaces it.
    replace: Option<PathBuf>,
    busy: bool,
}

struct ExamplesOption {
    count: usize,
    include: bool,
    rebuild: Rc<dyn Fn(bool) -> Export>,
}

impl ExportForm {
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = expand_home(self.path.read(cx).value().trim());
        let dir = current
            .parent()
            .filter(|d| d.is_dir())
            .map(Path::to_path_buf)
            .or_else(dirs_home)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = current.file_name().map(|n| n.to_string_lossy().to_string());
        let rx = cx.prompt_for_new_path(&dir, name.as_deref());
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(p))) => {
                    let p = p.display().to_string();
                    this.path.update(cx, |s, cx| s.set_value(p, window, cx));
                    this.replace = None;
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(e)) => {
                    this.error = Some(
                        format!("The file dialog is not available ({e}). Enter the path instead.")
                            .into(),
                    );
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let raw = self.path.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.error = Some("Enter a file path.".into());
            cx.notify();
            return;
        }
        let path = expand_home(&raw);
        if path.is_dir() {
            self.error = Some(format!("{} is a folder.", path.display()).into());
            cx.notify();
            return;
        }
        if path.exists() && self.replace.as_ref() != Some(&path) {
            self.error = Some(
                format!(
                    "{} exists. Click Export again to replace it.",
                    path.display()
                )
                .into(),
            );
            self.replace = Some(path);
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        let json = self.export.json.clone();
        let target = path.clone();
        let task = cx.background_spawn(async move { std::fs::write(&target, json) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Err(e) => {
                        this.error = Some(format!("{}: {e}", path.display()).into());
                        cx.notify();
                    }
                    Ok(()) => {
                        close(window, cx);
                        let summary = format!(
                            "Exported {} to {} in Postman format. Credentials are never exported.",
                            this.what,
                            path.display()
                        );
                        if this.export.notes.is_empty() {
                            this.workspace
                                .update(cx, |ws, cx| ws.toast(summary, window, cx))
                                .ok();
                        } else {
                            report(
                                window,
                                cx,
                                "Export report",
                                summary,
                                report_lines(&this.export.notes),
                            );
                        }
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ExportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.path).small()))
                    .child(
                        Button::new("export-browse")
                            .small()
                            .label("Browse…")
                            .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                    ),
            )
            .when_some(
                self.examples.as_ref().map(|o| (o.count, o.include)),
                |el, (count, include)| {
                    el.child(
                        Checkbox::new("export-examples")
                            .label(format!("Include saved example responses ({count})"))
                            .checked(include)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(o) = &mut this.examples {
                                    o.include = *checked;
                                    this.export = (o.rebuild)(*checked);
                                }
                                cx.notify();
                            })),
                    )
                },
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                "Credentials (secret variables, auth values, sensitive headers and query \
                 parameters) are left empty; {{variable}} references are kept. Everything \
                 that is left out is listed afterwards.",
            ))
            .when_some(self.error.clone(), |el, e| {
                el.child(div().text_sm().text_color(theme.danger).child(e))
            })
            .child(footer(
                close,
                if self.busy { "Exporting…" } else { "Export" },
                false,
                move |window, cx| {
                    this.update(cx, |f, cx| {
                        if !f.busy {
                            f.run(window, cx);
                        }
                    })
                    .ok();
                },
            ))
    }
}

/// A file name for an export: the name with anything unusual replaced.
fn export_file_name(name: &str, suffix: &str) -> String {
    let mut stem = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() || c == '_' {
            stem.push(c);
        } else if !stem.is_empty() && !stem.ends_with('-') {
            stem.push('-');
        }
    }
    let stem = stem.trim_end_matches('-');
    let stem = if stem.is_empty() { "export" } else { stem };
    format!("{stem}.{suffix}")
}

#[allow(clippy::too_many_arguments)]
fn open_export(
    workspace: WeakEntity<Workspace>,
    title: &'static str,
    what: String,
    file_name: String,
    export: Export,
    examples: Option<ExamplesOption>,
    window: &mut Window,
    cx: &mut App,
) {
    let dir = dirs_home().map(|h| {
        let downloads = h.join("Downloads");
        if downloads.is_dir() { downloads } else { h }
    });
    let default = dir
        .map(|d| d.join(&file_name))
        .unwrap_or_else(|| PathBuf::from(&file_name));
    let form = cx.new(|cx| ExportForm {
        workspace,
        what,
        export,
        examples,
        path: cx.new(|cx| InputState::new(window, cx).default_value(default.display().to_string())),
        error: None,
        replace: None,
        busy: false,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title).w(px(620.)).child(form.clone())
    });
}

/// Exports a collection (`folder` empty) or one of its folders.
pub fn export_collection(
    ws: &mut Workspace,
    cid: &str,
    folder: &[usize],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    use oxide_core::postman::ExportOptions;
    let Some(c) = ws.collections.iter().find(|c| c.id == cid).cloned() else {
        return;
    };
    let (name, title) = if folder.is_empty() {
        (c.name.clone(), "Export collection")
    } else {
        match c.item(folder) {
            Some(Item::Folder(f)) => (f.name.clone(), "Export folder"),
            _ => return,
        }
    };
    fn example_count(items: &[Item]) -> usize {
        items
            .iter()
            .map(|i| match i {
                Item::Request(r) => r.examples.len(),
                Item::Folder(f) => example_count(&f.items),
            })
            .sum()
    }
    let Some(count) = c.children(folder).map(|items| example_count(items)) else {
        return;
    };
    let path = folder.to_vec();
    let collection = Rc::new(c);
    let rebuild: Rc<dyn Fn(bool) -> Export> = Rc::new(move |include_examples| {
        let options = ExportOptions { include_examples };
        if path.is_empty() {
            oxide_core::postman::export_collection_with(&collection, options)
        } else {
            oxide_core::postman::export_folder(&collection, &path, options).unwrap_or_else(|| {
                oxide_core::postman::export_collection_with(&collection, options)
            })
        }
    });
    let export = rebuild(true);
    let file = export_file_name(&name, "postman_collection.json");
    let what = if folder.is_empty() {
        format!("collection \"{name}\"")
    } else {
        format!("folder \"{name}\" (as a collection)")
    };
    let examples = (count > 0).then(|| ExamplesOption {
        count,
        include: true,
        rebuild,
    });
    open_export(
        cx.entity().downgrade(),
        title,
        what,
        file,
        export,
        examples,
        window,
        cx,
    );
}

/// A path in `dir` for `name` that does not exist yet.
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = name.split_once('.').unwrap_or((name, "json"));
    (2..)
        .map(|n| dir.join(format!("{stem}-{n}.{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Every collection and environment, one Postman file each, into a folder
/// the user picks. Existing files are never replaced.
pub fn export_all(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ws.collections.is_empty() && ws.environments.is_empty() {
        ws.toast("There is nothing to export yet.", window, cx);
        return;
    }
    let mut files: Vec<(String, Export)> = ws
        .collections
        .iter()
        .map(|c| {
            (
                export_file_name(&c.name, "postman_collection.json"),
                oxide_core::postman::export_collection(c),
            )
        })
        .collect();
    files.extend(ws.environments.iter().map(|e| {
        (
            export_file_name(&e.name, "postman_environment.json"),
            oxide_core::postman::export_environment(e),
        )
    }));
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Export here".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let dir = match rx.await {
            Ok(Ok(Some(paths))) => paths.into_iter().next(),
            Ok(Err(e)) => {
                this.update_in(cx, |ws, window, cx| {
                    ws.notify_lines(
                        "The folder picker is not available",
                        &[e.to_string()],
                        window,
                        cx,
                    )
                })
                .ok();
                None
            }
            _ => None,
        };
        let Some(dir) = dir else { return };
        let target = dir.clone();
        let written = cx
            .background_spawn(async move {
                let mut lines = Vec::new();
                let mut count = 0;
                for (name, export) in files {
                    let path = free_path(&target, &name);
                    match std::fs::write(&path, &export.json) {
                        Ok(()) => {
                            count += 1;
                            let file = path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            lines.extend(
                                report_lines(&export.notes)
                                    .into_iter()
                                    .map(|l| format!("{file} · {l}")),
                            );
                        }
                        Err(e) => lines.push(format!("{}: {e}", path.display())),
                    }
                }
                (count, lines)
            })
            .await;
        this.update_in(cx, |ws, window, cx| {
            let (count, lines) = written;
            let summary = format!(
                "Exported {count} file(s) to {} in Postman format. Credentials are never exported.",
                dir.display()
            );
            if lines.is_empty() {
                ws.toast(summary, window, cx);
            } else {
                report(window, cx, "Export report", summary, lines);
            }
        })
        .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn export_file_names() {
        assert_eq!(
            export_file_name("Shop API (local)", "json"),
            "Shop-API-local.json"
        );
        assert_eq!(export_file_name("  ", "json"), "export.json");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_path(dir.path(), "a.json"), dir.path().join("a.json"));
        std::fs::write(dir.path().join("a.postman_collection.json"), "").unwrap();
        assert_eq!(
            free_path(dir.path(), "a.postman_collection.json"),
            dir.path().join("a-2.postman_collection.json")
        );
        assert_eq!(
            export_file_name("Bestellungen Ü", "json"),
            "Bestellungen-Ü.json"
        );
    }
}
