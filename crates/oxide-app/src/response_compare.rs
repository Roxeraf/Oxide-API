//! Compares recent text responses without writing their contents into the history database.

use std::{sync::Arc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, WindowExt as _, button::Button, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

#[derive(Clone)]
pub struct Snapshot {
    pub body: Arc<str>,
    pub status: u16,
    pub duration: Duration,
}

const LIMIT: usize = 150;

fn describe(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "—".into();
    };
    let text = value.to_string();
    let mut chars = text.chars();
    let mut short: String = chars.by_ref().take(112).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

fn json_diff(
    path: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    rows: &mut Vec<(String, String, String)>,
) {
    if before == after || rows.len() >= LIMIT {
        return;
    }
    match (before, after) {
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            let keys = left
                .keys()
                .chain(right.keys())
                .collect::<std::collections::BTreeSet<_>>();
            for key in keys {
                let key_path = key.replace('~', "~0").replace('/', "~1");
                json_diff(
                    &format!("{path}/{key_path}"),
                    left.get(key),
                    right.get(key),
                    rows,
                );
                if rows.len() >= LIMIT {
                    break;
                }
            }
        }
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            for index in 0..left.len().max(right.len()) {
                json_diff(
                    &format!("{path}/{index}"),
                    left.get(index),
                    right.get(index),
                    rows,
                );
                if rows.len() >= LIMIT {
                    break;
                }
            }
        }
        _ => rows.push((
            if path.is_empty() {
                "/".into()
            } else {
                path.to_string()
            },
            describe(before),
            describe(after),
        )),
    }
}

fn diff(before: &str, after: &str) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    if let (Ok(before), Ok(after)) = (
        serde_json::from_str::<Value>(before),
        serde_json::from_str::<Value>(after),
    ) {
        json_diff("", Some(&before), Some(&after), &mut rows);
    } else {
        let before: Vec<_> = before.lines().collect();
        let after: Vec<_> = after.lines().collect();
        for index in 0..before.len().max(after.len()) {
            if before.get(index) != after.get(index) {
                rows.push((
                    format!("Line {}", index + 1),
                    before
                        .get(index)
                        .unwrap_or(&"—")
                        .chars()
                        .take(120)
                        .collect(),
                    after.get(index).unwrap_or(&"—").chars().take(120).collect(),
                ));
                if rows.len() >= LIMIT {
                    break;
                }
            }
        }
    }
    rows
}

pub fn open(reference: Snapshot, current: Snapshot, window: &mut Window, cx: &mut App) {
    let rows = diff(&reference.body, &current.body);
    let summary = format!(
        "HTTP {} → {}   ·   {} → {}",
        reference.status,
        current.status,
        oxide_core::format::human_duration(reference.duration),
        oxide_core::format::human_duration(current.duration)
    );
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme().clone();
        dialog.title("Response comparison").w(px(850.)).child(
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(summary.clone()),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(div().w(px(150.)).child("Path"))
                        .child(div().flex_1().child("History reference"))
                        .child(div().flex_1().child("Current response")),
                )
                .child(
                    v_flex()
                        .id("response-diff")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .gap_1()
                        .when(rows.is_empty(), |element| {
                            element.child(div().text_sm().child("The response bodies match."))
                        })
                        .children(rows.iter().enumerate().map(|(index, (path, old, new))| {
                            h_flex()
                                .id(("diff", index))
                                .items_start()
                                .gap_3()
                                .py_2()
                                .border_t_1()
                                .border_color(theme.border)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .child(div().w(px(150.)).truncate().child(path.clone()))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(theme.danger)
                                        .child(old.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(theme.success)
                                        .child(new.clone()),
                                )
                        })),
                )
                .when(rows.len() >= LIMIT, |element| {
                    element.child(div().text_xs().child("Showing the first 150 differences."))
                })
                .child(
                    h_flex().justify_end().child(
                        Button::new("close-compare")
                            .small()
                            .label("Done")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                ),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    #[test]
    fn compares_nested_values_by_pointer() {
        let rows = diff(
            r#"{"order":{"id":1},"tags":["a"]}"#,
            r#"{"order":{"id":2},"tags":["a","b"]}"#,
        );
        assert_eq!(
            rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["/order/id", "/tags/1"]
        );
    }
}
