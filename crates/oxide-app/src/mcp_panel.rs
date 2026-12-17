//! Setup and diagnostics for local MCP clients.

use std::{io, path::PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    Services,
    mcp_setup::{self, Client, Launch, Registration},
    style,
};

struct ClientRow {
    client: Client,
    path: PathBuf,
    registration: io::Result<Registration>,
}

struct Status {
    server: Result<(), String>,
    clients: Vec<ClientRow>,
}

#[derive(Clone, Copy)]
enum Change {
    Connect(Client),
    Disconnect(Client),
}

impl Change {
    fn client(self) -> Client {
        match self {
            Self::Connect(client) | Self::Disconnect(client) => client,
        }
    }

    fn detail(self) -> String {
        match self {
            Self::Connect(client) => format!(
                "Oxide was added. Restart {} to load the connection.",
                client.title()
            ),
            Self::Disconnect(client) => format!(
                "Oxide was removed. Restart {} to apply the change.",
                client.title()
            ),
        }
    }
}

struct Panel {
    services: Services,
    status: Option<Status>,
    pending: bool,
    notice: Option<Result<String, String>>,
}

pub fn open(services: Services, window: &mut Window, cx: &mut App) {
    let panel = cx.new(|cx| {
        let mut panel = Panel {
            services,
            status: None,
            pending: false,
            notice: None,
        };
        panel.refresh(None, window, cx);
        panel
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("MCP integrations")
            .w(px(620.))
            .child(panel.clone())
    });
}

impl Panel {
    fn refresh(&mut self, change: Option<Change>, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.notice = None;
        cx.notify();
        let data_dir = self.services.data_dir.clone();
        let runtime = self.services.runtime.clone();
        let task = self.services.runtime.spawn_blocking(move || {
            let launch = Launch::discover(data_dir.as_deref());
            let notice = change.map(|change| apply(change, launch.as_ref()));
            let server = launch
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|launch| runtime.block_on(launch.test()));
            let clients = [Client::Desktop, Client::Code]
                .into_iter()
                .filter_map(|client| {
                    let path = client.config_path()?;
                    let registration = launch
                        .as_ref()
                        .map_err(|error| io::Error::other(error.clone()))
                        .and_then(|launch| mcp_setup::inspect(client, &path, launch));
                    Some(ClientRow {
                        client,
                        path,
                        registration,
                    })
                })
                .collect();
            (Status { server, clients }, notice)
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |panel, cx| {
                panel.pending = false;
                match outcome {
                    Ok((status, notice)) => {
                        panel.status = Some(status);
                        panel.notice = notice;
                    }
                    Err(_) => {
                        panel.notice = Some(Err(
                            "The local MCP check could not finish. Try again.".into(),
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_server(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (icon, color, label) = match &self.status {
            _ if self.pending => (
                IconName::Clock,
                theme.muted_foreground,
                "Checking local server…",
            ),
            Some(status) if status.server.is_ok() => {
                (IconName::Check, theme.success, "Local server ready")
            }
            Some(_) => (
                IconName::CircleAlert,
                theme.warning,
                "Local server unavailable",
            ),
            None => (
                IconName::CircleAlert,
                theme.warning,
                "Local server unchecked",
            ),
        };
        let details = match self.status.as_ref().map(|status| &status.server) {
            Some(Err(error)) if !self.pending => error.as_str(),
            _ => "Clients start Oxide on demand. Requests are limited to GET, HEAD and OPTIONS.",
        };
        h_flex()
            .items_start()
            .gap_3()
            .p_3()
            .rounded(style::CONTROL_RADIUS)
            .bg(theme.title_bar)
            .border_1()
            .border_color(theme.border)
            .child(Icon::new(icon).size(px(16.)).mt(px(2.)).text_color(color))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(details.to_owned()),
                    ),
            )
            .child(
                Button::new("test-mcp")
                    .small()
                    .label("Test connection")
                    .disabled(self.pending)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(None, window, cx))),
            )
    }

    fn render_client(&self, row: &ClientRow, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let server_ready = self
            .status
            .as_ref()
            .is_some_and(|status| status.server.is_ok());
        let client = row.client;
        let (detail, color) = match &row.registration {
            Ok(Registration::Missing) if client == Client::Code => (
                "Available in all your Claude Code projects.".into(),
                theme.muted_foreground,
            ),
            Ok(Registration::Missing) => (
                "Add Oxide to the desktop app.".into(),
                theme.muted_foreground,
            ),
            Ok(Registration::Configured) => ("Configured".into(), theme.success),
            Ok(Registration::Existing) => (
                "An Oxide entry already exists in this client's settings.".into(),
                theme.warning,
            ),
            Err(_) if !server_ready => (
                "Requires the local Oxide server.".into(),
                theme.muted_foreground,
            ),
            Err(error) => (error.to_string(), theme.warning),
        };
        let path = row.path.clone();
        let action = match row.registration {
            Ok(Registration::Missing) => Button::new(("connect-mcp", client as usize))
                .small()
                .primary()
                .label("Connect")
                .accessibility_label(format!("Connect {}", client.title()))
                .disabled(self.pending || !server_ready)
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.refresh(Some(Change::Connect(client)), window, cx)
                })),
            Ok(Registration::Configured) => Button::new(("disconnect-mcp", client as usize))
                .small()
                .label("Disconnect")
                .accessibility_label(format!("Disconnect {}", client.title()))
                .disabled(self.pending)
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.refresh(Some(Change::Disconnect(client)), window, cx)
                })),
            _ => Button::new(("show-mcp-config", client as usize))
                .small()
                .label("Show config")
                .accessibility_label(format!("Show {} config", client.title()))
                .disabled(self.pending || !server_ready)
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
        };
        h_flex()
            .gap_3()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(client.title()),
                    )
                    .child(div().text_xs().text_color(color).child(detail)),
            )
            .child(action)
    }
}

fn apply(change: Change, launch: Result<&Launch, &String>) -> Result<String, String> {
    let launch = launch.map_err(Clone::clone)?;
    let client = change.client();
    let path = client
        .config_path()
        .ok_or("Could not locate the client configuration.")?;
    mcp_setup::configure(client, &path, launch, matches!(change, Change::Connect(_)))
        .map_err(|error| format!("Could not update {}. {error}", client.title()))?;
    Ok(change.detail())
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let content_height = (window.viewport_size().height - px(180.)).max(px(180.));
        let rows = self
            .status
            .as_ref()
            .map(|status| {
                status
                    .clients
                    .iter()
                    .map(|row| self.render_client(row, cx))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .id("mcp-content")
                    .gap_3()
                    .max_h(content_height)
                    .overflow_y_scroll()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Let an AI client read your saved collections and send requests with your Oxide authentication."),
                    )
                    .child(self.render_server(cx))
                    .when(!rows.is_empty(), |pane| pane.child(v_flex().children(rows)))
                    .when_some(self.notice.clone(), |pane, notice| {
                        let (message, color) = match notice {
                            Ok(message) => (message, theme.success),
                            Err(message) => (message, theme.danger),
                        };
                        pane.child(div().text_sm().text_color(color).child(message))
                    }),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("close-mcp").small().label("Done")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}
