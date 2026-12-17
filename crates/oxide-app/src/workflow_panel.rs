use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{
    collection::{Collection, Environment},
    workflow::{Step, Workflow},
};
use oxide_http::{CancellationToken, workflow::WorkflowResult};

use crate::{Services, workspace::Workspace};

struct RunPanel {
    source: Entity<EditorState>,
    collections: Vec<Collection>,
    environment: Option<Environment>,
    services: Services,
    running: Option<CancellationToken>,
    error: Option<String>,
    result: Option<WorkflowResult>,
}

impl Drop for RunPanel {
    fn drop(&mut self) {
        if let Some(cancel) = &self.running {
            cancel.cancel();
        }
    }
}

pub fn open(workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let candidate = workspace
        .active_tab()
        .and_then(|tab| tab.read(cx).origin.as_ref())
        .and_then(|origin| {
            let collection = workspace
                .collections
                .iter()
                .find(|c| c.id == origin.collection_id)?;
            Some((collection.name.clone(), origin.request_id.clone()))
        });
    let template = candidate
        .map(|(collection, request)| Step {
            collection,
            request,
            status: None,
            equals: Default::default(),
            capture: Default::default(),
        })
        .into_iter()
        .collect();
    let text = serde_json::to_string_pretty(&Workflow { steps: template }).unwrap_or_default();
    let environment = workspace.active_environment().cloned();
    let panel = cx.new(|cx| RunPanel {
        source: cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .default_value(text)
        }),
        collections: workspace.collections.clone(),
        environment,
        services: workspace.services.clone(),
        running: None,
        error: None,
        result: None,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Request workflow")
            .w(px(690.))
            .child(panel.clone())
    });
}

impl RunPanel {
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let source = self.source.read(cx).value().to_string();
        let prepared = Workflow::parse(&source)
            .and_then(|workflow| workflow.prepare(&self.collections, self.environment.as_ref()));
        let plan = match prepared {
            Ok(plan) => plan,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let engine = self.services.engine.clone();
        let tokens = self.services.tokens.clone();
        let cancel = CancellationToken::new();
        self.running = Some(cancel.clone());
        self.error = None;
        self.result = None;
        cx.notify();
        let task = self.services.runtime.spawn(async move {
            oxide_http::workflow::run(plan, &engine, &tokens, cancel, |_, _| Ok(())).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update(cx, |panel, cx| {
                panel.running = None;
                match result {
                    Ok(result) => panel.result = Some(result),
                    Err(_) => panel.error = Some("The workflow runner stopped.".into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self
            .services
            .data_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let path = cx.prompt_for_new_path(&dir, Some("workflow.json"));
        let source = self.source.read(cx).value().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = cx
                .background_spawn(async move { std::fs::write(path, source) })
                .await;
            if let Err(error) = result {
                this.update(cx, |panel, cx| {
                    panel.error = Some(error.to_string());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn open_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open workflow".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let text = cx
                .background_spawn(async move { std::fs::read_to_string(path) })
                .await;
            this.update_in(cx, |panel, window, cx| {
                match text {
                    Ok(source) => panel
                        .source
                        .update(cx, |editor, cx| editor.set_value(source, window, cx)),
                    Err(error) => panel.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for RunPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let busy = self.running.is_some();
        let height = (window.viewport_size().height - px(295.)).clamp(px(105.), px(270.));
        let environment = self
            .environment
            .as_ref()
            .map_or("No environment", |env| env.name.as_str());
        v_flex().gap_3()
            .child(div().text_sm().child(format!("Environment · {environment}")))
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                "Each step names a saved collection and request. Add status, equals (JSON Pointer → expected value), or capture (variable → JSON Pointer)."))
            .child(div().h(height).child(Editor::new(&self.source).h_full()))
            .when_some(self.error.clone(), |element, error| {
                element.child(div().text_xs().text_color(theme.danger).child(error))
            })
            .when_some(self.result.as_ref(), |element, result| {
                element.child(v_flex().id("workflow-results").max_h(px(100.)).overflow_y_scroll().gap_1()
                    .child(div().text_sm().text_color(if result.passed {theme.success} else {theme.danger})
                        .child(if result.passed { "Workflow passed" } else { "Workflow stopped" }))
                    .children(result.steps.iter().map(|step| div().text_xs().child(format!(
                        "{} / {} · {} · {}", step.collection, step.request,
                        step.status.map_or_else(|| "—".into(), |code| code.to_string()), step.detail
                    )))))
            })
            .child(h_flex().gap_2()
                .child(Button::new("workflow-open").small().label("Open JSON…").disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.open_file(window, cx))))
                .child(Button::new("workflow-save").small().label("Save JSON…")
                    .on_click(cx.listener(|this, _, window, cx| this.save_file(window, cx))))
                .child(Button::new("workflow-copy").small().label("Copy JSON")
                    .on_click(cx.listener(|this, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(this.source.read(cx).value().to_string())))))
                .child(div().flex_1())
                .when_some(self.running.clone(), |element, cancel| element.child(
                    Button::new("workflow-cancel").small().label("Cancel").on_click(move |_, _, _| cancel.cancel())
                ))
                .child(Button::new("workflow-run").primary().small().label(if busy { "Running…" } else { "Run workflow" }).disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.run(window, cx)))))
    }
}
