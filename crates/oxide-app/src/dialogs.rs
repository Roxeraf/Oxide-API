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
use oxide_core::RequestSpec;
use oxide_core::collection::{Collection, EnvVar, Environment, Item};
use oxide_core::postman::{Export, ImportNote};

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
    collection: Option<String>,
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

    /// Writes the editor fields back into the selected environment.
    fn commit(&mut self, cx: &App) {
        let Some(ix) = self.selected else { return };
        let Some(env) = self.envs.get_mut(ix) else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_string();
        if !name.is_empty() {
            env.name = name;
        }
        env.vars = self
            .rows
            .iter()
            .filter_map(|r| {
                let name = r.name.read(cx).value().trim().to_string();
                (!name.is_empty()).then(|| EnvVar {
                    name,
                    value: r.value.read(cx).value().to_string(),
                    secret: r.secret,
                    enabled: r.enabled,
                })
            })
            .collect();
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
        let collection = self.collection.clone();
        self.workspace
            .update(cx, |ws, cx| match collection {
                Some(cid) => {
                    let vars = envs.into_iter().next().map(|e| e.vars).unwrap_or_default();
                    ws.set_collection_variables(&cid, vars, window, cx);
                }
                None => ws.apply_environments(envs, deleted, window, cx),
            })
            .ok();
    }
}

impl Render for EnvEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        let in_collection = self.collection.is_some();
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
                    .min_h(px(260.))
                    .child(list)
                    .child(editor),
            )
            .child(footer(close, "Save", false, move |window, cx| {
                this.update(cx, |e, cx| e.save(window, cx)).ok();
            }))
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
            collection: None,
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
    ws: &mut Workspace,
    cid: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(c) = ws.collections.iter().find(|c| c.id == cid) else {
        return;
    };
    let pseudo = Environment {
        id: c.id.clone(),
        name: c.name.clone(),
        vars: c.variables.clone(),
    };
    let title = format!("Variables · {}", c.name);
    let workspace = cx.entity().downgrade();
    let cid = cid.to_string();
    let editor = cx.new(|cx| {
        let mut e = EnvEditor {
            workspace,
            collection: Some(cid),
            envs: vec![pseudo],
            deleted: Vec::new(),
            selected: None,
            name: cx.new(|cx| InputState::new(window, cx)),
            rows: Vec::new(),
        };
        e.select(Some(0), window, cx);
        e
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(720.))
            .child(editor.clone())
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
    Collection(oxide_core::postman::CollectionImport),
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
    use oxide_core::postman::{PostmanError, import_collection, import_environment};
    match import_collection(&text) {
        Ok(c) => Ok(Imported::Collection(c)),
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
                                this.workspace
                                    .update(cx, |ws, cx| apply_import(ws, imported, window, cx))
                                    .ok();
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

fn apply_import(
    ws: &mut Workspace,
    imported: Imported,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match imported {
        Imported::Collection(imp) => {
            let name = imp.collection.name.clone();
            let count = imp.collection.request_count();
            ws.add_collection(imp.collection, window, cx);
            let summary =
                format!("Imported \"{name}\" with {count} request(s). Scripts were not run.");
            if imp.notes.is_empty() {
                ws.toast(summary, window, cx);
            } else {
                report(
                    window,
                    cx,
                    "Import report",
                    summary,
                    report_lines(&imp.notes),
                );
            }
        }
        Imported::Environment(env) => {
            let name = env.name.clone();
            let n = env.vars.len();
            let secrets = env.vars.iter().filter(|v| v.secret).count();
            let mut envs = ws.environments.clone();
            envs.push(env);
            ws.apply_environments(envs, Vec::new(), window, cx);
            ws.toast(
                format!("Imported environment \"{name}\" with {n} variable(s), {secrets} secret."),
                window,
                cx,
            );
        }
    }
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
                    .child(Tab::new().label("Postman file"))
                    .child(Tab::new().label("cURL command"))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.kind = if *ix == 0 { ImportKind::File } else { ImportKind::Curl };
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
                            .child(
                                Button::new("browse")
                                    .small()
                                    .label("Browse…")
                                    .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                            ),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Postman Collection v2.0/v2.1 or Postman environment (JSON). Scripts are never run; \
                         everything that is not imported is listed afterwards.",
                    ))
                    .into_any_element(),
                ImportKind::Curl => v_flex()
                    .gap_2()
                    .child(div().h(px(160.)).child(Editor::new(&self.curl).h_full()))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Opens in a new tab. Unsupported flags are listed after import.",
                    ))
                    .into_any_element(),
            })
            .when_some(self.error.clone(), |el, e| el.child(div().text_sm().text_color(theme.danger).child(e)))
            .child(footer(close, if self.busy { "Importing…" } else { "Import" }, false, move |window, cx| {
                this.update(cx, |f, cx| {
                    if !f.busy {
                        f.run(window, cx);
                    }
                })
                .ok();
            }))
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
            path: cx.new(|cx| InputState::new(window, cx).placeholder("Path to a .json export")),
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
    path: Entity<InputState>,
    error: Option<SharedString>,
    /// The file exists and the user has been told; the next click replaces it.
    replace: Option<PathBuf>,
    busy: bool,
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

fn open_export(
    workspace: WeakEntity<Workspace>,
    title: &'static str,
    what: String,
    file_name: String,
    export: Export,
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
        path: cx.new(|cx| InputState::new(window, cx).default_value(default.display().to_string())),
        error: None,
        replace: None,
        busy: false,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title).w(px(620.)).child(form.clone())
    });
}

pub fn export_collection(
    ws: &mut Workspace,
    cid: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(c) = ws.collections.iter().find(|c| c.id == cid) else {
        return;
    };
    let export = oxide_core::postman::export_collection(c);
    let file = export_file_name(&c.name, "postman_collection.json");
    let what = format!("collection \"{}\"", c.name);
    open_export(
        cx.entity().downgrade(),
        "Export collection",
        what,
        file,
        export,
        window,
        cx,
    );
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
        assert_eq!(
            export_file_name("Bestellungen Ü", "json"),
            "Bestellungen-Ü.json"
        );
    }
}
