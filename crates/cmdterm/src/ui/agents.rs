//! The rail's Projects and Agents tabs, and the Agents tab's list: one row
//! per agent, running or ended, from `Inner::agent_rows` (`forges.rs`).
//! Finished agents whose branch is not merged stay expanded on top, most
//! urgent first; working ones, empty sessions that left nothing to merge,
//! merged ones and the earlier sessions, last first, sit in groups that
//! start collapsed. A click on a running agent
//! shows its worktree with the agent's tab and pane focused; on an ended
//! session it resumes the session. A secondary click opens the row's
//! context menu: mark the session done, which moves it from Finished to a
//! collapsed Done group until the agent works again, or take the mark
//! away, and fetch, pull and push the worktree's branch as the
//! worktree's own menu in the Projects tab does.

use schnellui::layout::EdgeInsets;
use schnellui::widgets::{
    Align, Button, Column, ContextMenu, ContextMenuItem, ListRow, Pad, Row, Tab, TabAppearance,
    TabBar, Text, ThemeProvider, View,
};
use schnellui_icons_md::{MdIcon, outlined};

use super::Fill;
use super::theme::Scheme;
use crate::forges::{AgentGroup, AgentRow};
use crate::term::Attention;
use crate::workspace::{Inner, RailTab, Workspace};

/// The rail's width inside its right border.
fn rail_inner() -> f32 {
    super::rail_width() - 1.0
}
const PAD: f32 = 12.0;
const INDENT: f32 = 12.0;
/// Height of the tab strip, its bottom rule included.
pub const TABS_HEIGHT: f32 = 33.0;
/// Width of the discussion button beside a row.
const DISCUSSION_WIDTH: f32 = 30.0;

/// The Projects and Agents tabs. The Agents tab counts finished agents.
pub fn tabs(ws: &Workspace) -> impl View + use<> {
    let inner = ws.borrow();
    let (scheme, tr) = (inner.scheme, inner.tr);
    let finished = inner
        .agent_rows()
        .iter()
        .filter(|row| row.group == AgentGroup::Finished)
        .count();
    let current = inner.rail_tab;
    drop(inner);
    let agents = if finished == 0 {
        tr.agents_tab.to_owned()
    } else {
        (tr.agents_tab_count)(finished)
    };
    // The tab not shown is in the muted color, so the underline is not
    // the only thing that tells the two apart.
    let tab = |title: String, tab: RailTab| {
        let pick = ws.clone();
        let theme = if current == tab {
            scheme.theme()
        } else {
            scheme.muted_theme()
        };
        ThemeProvider::new(
            theme,
            Tab::new(title)
                .appearance(TabAppearance::Underline)
                .text_size(13.0)
                .padding_h(12.0)
                .min_height(TABS_HEIGHT - 1.0)
                .indicator(scheme.lanes[0], 2.0)
                .selected(current == tab)
                .on_select(move || pick.set_rail_tab(tab)),
        )
    };
    Column::new()
        .width(rail_inner())
        .child(
            Pad::insets(EdgeInsets::symmetric(PAD - 12.0, 0.0)).child(super::Named(
                tr.sidebar_sections.into(),
                TabBar::new()
                    .gap(0.0)
                    .child(tab(tr.projects.to_owned(), RailTab::Projects))
                    .child(tab(agents, RailTab::Agents)),
            )),
        )
        .child(Fill::new(rail_inner(), 1.0, scheme.line))
}

/// The Agents tab's rows, into `list`.
pub fn agents(mut list: Column, ws: &Workspace, inner: &Inner) -> Column {
    let (scheme, tr) = (inner.scheme, inner.tr);
    let mut rows = inner.agent_rows();
    if rows.is_empty() {
        // Say what fills the list and offer the way to fill it.
        let start = ws.clone();
        let has_worktree = inner.active_key().is_some();
        return list
            .child(
                Pad::insets(EdgeInsets {
                    left: PAD,
                    right: PAD,
                    top: 10.0,
                    bottom: 2.0,
                })
                .child(Text::new(tr.agents_none).size(13.0)),
            )
            .child(
                Pad::insets(EdgeInsets::symmetric(PAD, 2.0)).child(ThemeProvider::new(
                    scheme.muted_theme(),
                    Column::new().width(rail_inner() - PAD * 2.0).child(
                        Text::new(tr.agents_none_hint)
                            .size(12.0)
                            .wrap(schnellui::widgets::WrapMode::Word),
                    ),
                )),
            )
            .child(
                Pad::insets(EdgeInsets::symmetric(PAD, 8.0)).child(
                    // The page's one action, so it is the filled button.
                    Button::new(tr.agents_start)
                        .appearance(schnellui::widgets::ButtonAppearance::Solid)
                        .text_size(13.0)
                        .height(30.0)
                        .disabled(!has_worktree)
                        .on_click(move || start.open_agent_list()),
                ),
            );
    }
    // Most urgent first, earlier sessions last seen first; the sort is
    // stable, so project order stays.
    rows.sort_by_key(AgentRow::order);
    list = list.child(section(scheme, tr.agents_finished));
    let finished = rows.iter().filter(|r| r.group == AgentGroup::Finished);
    let mut any = false;
    for row in finished {
        any = true;
        list = list.child(agent_row(ws, inner, row, None));
    }
    if !any {
        list = list.child(note(scheme, tr.agents_none_finished.to_owned()));
    }
    for (index, group) in [
        (0, AgentGroup::Working),
        (3, AgentGroup::Empty),
        (4, AgentGroup::Done),
        (1, AgentGroup::Merged),
        (2, AgentGroup::Earlier),
    ] {
        let count = rows.iter().filter(|r| r.group == group).count();
        if count == 0 {
            continue;
        }
        let expanded = inner.agents_expanded[index];
        let toggle = ws.clone();
        list = list.child(
            Pad::insets(EdgeInsets {
                top: 8.0,
                ..EdgeInsets::default()
            })
            .child(
                ListRow::new(format!(
                    "{} {} ({count})",
                    if expanded { "▾" } else { "▸" },
                    group.label(tr)
                ))
                .width(rail_inner())
                .height(28.0)
                .on_click(move || toggle.toggle_agent_group(index)),
            ),
        );
        if expanded {
            for row in rows.iter().filter(|r| r.group == group) {
                list = list.child(agent_row(ws, inner, row, None));
            }
        }
    }
    list
}

/// One list in rank order, independent of which groups the user opened.
pub fn results(
    mut list: Column,
    ws: &Workspace,
    inner: &Inner,
    rows: &[AgentRow],
    highlight: usize,
) -> Column {
    if rows.is_empty() {
        return list.child(note(inner.scheme, inner.tr.search_no_agent.to_owned()));
    }
    for (index, row) in rows.iter().enumerate() {
        let selected = index == highlight;
        let item = agent_row(ws, inner, row, Some(selected));
        list = if selected && inner.rail_reveal.take() {
            list.child(Reveal(item))
        } else {
            list.child(item)
        };
    }
    list
}

/// Scroll to the result after typing or moving the highlight. Background
/// refreshes leave the user's scroll position alone.
struct Reveal<V>(V);

impl<V: View> View for Reveal<V> {
    fn build(
        self: Box<Self>,
        ctx: &mut schnellui::widgets::BuildCtx,
        parent: Option<schnellui::scene::WidgetId>,
    ) -> schnellui::scene::WidgetId {
        let id = Box::new(self.0).build(ctx, parent);
        schnellui::widgets::request_reveal(&ctx.runtime, id);
        id
    }
}

/// One agent: its title, the project and branch under it, and on
/// the right what the agent waits for or the change request's state. A
/// button beside it opens the change request's discussion when the forge
/// can show it.
fn agent_row(
    ws: &Workspace,
    inner: &Inner,
    row: &AgentRow,
    highlight: Option<bool>,
) -> impl View + use<> {
    let (scheme, tr) = (inner.scheme, inner.tr);
    let (open, discuss) = (ws.clone(), ws.clone());
    let (id, path, resume, panel) = (row.project, row.path.clone(), row.resume.clone(), row.panel);
    let discuss_path = row.path.clone();
    let mut place = match &row.branch {
        Some(branch) => format!("{} · {branch}", row.project_name),
        None => row.project_name.clone(),
    };
    if highlight.is_some()
        && let Some(name) = row.agent_name().filter(|name| *name != row.title)
    {
        place = format!("{name} · {place}");
    }
    // Only a row for the shown worktree is marked, and of its agents the
    // one in the focused pane.
    let active = !row.earlier
        && inner
            .state
            .active()
            .is_some_and(|p| p.id == row.project && p.current_worktree() == row.path)
        && row.panel.is_none_or(|panel| {
            inner
                .active_live()
                .and_then(|live| live.focused_panel())
                .is_some_and(|(focused, _)| *focused == panel)
        });
    let discussion = row.discussions && row.change.as_ref().is_some_and(|c| c.number.is_some());
    let width = if discussion {
        rail_inner() - INDENT - DISCUSSION_WIDTH
    } else {
        rail_inner() - INDENT
    };
    // Titles and messages go in whole: the row cuts them to its width and
    // shows them whole in its tooltip.
    let mut item = ListRow::new(row.title.clone())
        .width(width)
        .meta_size(12.0)
        .selected(highlight.unwrap_or(active))
        .selected_background(scheme.selected())
        .on_click(move || open.open_agent_row(id, &path, resume.as_ref(), panel));
    if highlight.is_some() {
        item = item.title_wrap(true).subtitle_wrap(true);
    }
    if highlight == Some(true) {
        item = item.accent_bar(scheme.lanes[0]);
    }
    let change = row.change_label(tr);
    if row.attention.wants_user() && !matches!(row.group, AgentGroup::Merged | AgentGroup::Done) {
        let color = scheme.attention_color(row.attention);
        let subtitle = if row.message.is_empty() {
            place
        } else {
            let message = row.message.split_whitespace().collect::<Vec<_>>().join(" ");
            if highlight.is_some() {
                format!("{place} · {message}")
            } else {
                message
            }
        };
        item = item
            .dot(color)
            .trailing(tr.attention_label(row.attention))
            .trailing_pill(color)
            .subtitle(subtitle)
            .value(match change {
                Some(change) => format!("{} · {change}", tr.attention_description(row.attention)),
                None => tr.attention_description(row.attention).to_owned(),
            });
    } else {
        item = item.subtitle(place);
        let status = if row.attention == Attention::Busy {
            Some(tr.attention_label(row.attention))
        } else if highlight.is_some() && change.is_none() {
            Some(match row.group {
                AgentGroup::Earlier => tr.agent_earlier,
                AgentGroup::Empty => tr.agent_empty,
                _ => row.group.label(tr),
            })
        } else {
            None
        };
        let trailing = match (status, change) {
            (Some(status), Some(change)) => format!("{status} · {change}"),
            (Some(status), None) => status.to_owned(),
            (None, Some(change)) => change,
            (None, None) => String::new(),
        };
        if !trailing.is_empty() {
            item = item.trailing(trailing);
        }
    }
    if let Some(menu) = agent_menu(ws, inner, row) {
        item = item.context_menu(menu);
    }
    let mut line = Row::new().align(Align::Center).child(item);
    if discussion {
        line = line.child(super::rail::icon_button(
            MdIcon::outlined("forum", outlined::ICON_FORUM).color(scheme.muted),
            Button::new((tr.discussion_open)(&row.title))
                .tooltip((tr.discussion_open)(&row.title))
                .on_click(move || discuss.open_discussion(id, &discuss_path)),
        ));
    }
    Pad::insets(EdgeInsets {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: INDENT,
    })
    .child(line)
}

/// The context menu of an agent's row: mark its session done, or not
/// done in the Done group, and fetch, pull and push its worktree's branch.
/// A working agent, a merged one and one without a kept session have
/// nothing to mark. `None` when the menu would be empty.
fn agent_menu(ws: &Workspace, inner: &Inner, row: &AgentRow) -> Option<ContextMenu> {
    let tr = inner.tr;
    let mut items = Vec::new();
    if row.recorded
        && let Some(session) = &row.session
    {
        let done = match row.group {
            AgentGroup::Done => Some(false),
            AgentGroup::Working | AgentGroup::Merged => None,
            AgentGroup::Finished | AgentGroup::Empty | AgentGroup::Earlier => Some(true),
        };
        if let Some(done) = done {
            let label = if done {
                tr.agent_mark_done
            } else {
                tr.agent_mark_not_done
            };
            let (mark, id, path, session) =
                (ws.clone(), row.project, row.path.clone(), session.clone());
            items.push(
                ContextMenuItem::new(label)
                    .on_select(move || mark.set_agent_done(id, &path, &session, done)),
            );
        }
    }
    let snapshot = inner.snapshots.get(&row.project);
    let worktree = snapshot.and_then(|s| s.worktrees.iter().find(|w| w.path == row.path));
    if let Some(worktree) = worktree.filter(|w| !w.bare) {
        let branch = super::rail::branch_name(worktree);
        let remote = super::rail::remote_items(ws, tr, snapshot, row.project, worktree, &branch);
        if !items.is_empty() && !remote.is_empty() {
            items.push(ContextMenuItem::separator());
        }
        items.extend(remote);
    }
    if items.is_empty() {
        return None;
    }
    let mut menu = ContextMenu::new().text_size(13.0).row_height(28.0);
    for item in items {
        menu = menu.item(item);
    }
    Some(menu)
}

fn section(scheme: &Scheme, title: &'static str) -> impl View + use<> {
    Pad::insets(EdgeInsets {
        top: 12.0,
        right: PAD,
        bottom: 4.0,
        left: PAD,
    })
    .child(ThemeProvider::new(
        scheme.muted_theme(),
        Text::new(title).size(12.0),
    ))
}

fn note(scheme: &Scheme, text: String) -> impl View + use<> {
    Pad::insets(EdgeInsets::symmetric(PAD, 6.0)).child(ThemeProvider::new(
        scheme.muted_theme(),
        Text::new(text).size(12.0).ellipsis(),
    ))
}
