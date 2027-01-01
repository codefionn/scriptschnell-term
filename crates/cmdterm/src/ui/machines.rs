//! The settings pages for the active project, remote machines (with its VPN
//! networks subpage), virtual machines and sandboxing (with its Files and
//! Hosts subpages).
//! Each page scrolls as a whole; `crate::machines` holds what they change.

use std::borrow::Cow;
use std::net::SocketAddr;

use crate::state::{EngineAccess, HOST_GROUPS, Runtime, SidecarEngine};
use schnellui::layout::EdgeInsets;
use schnellui::scene::ComponentRef;
use schnellui::widgets::{
    Align, Button, ButtonAppearance, Column, Dropdown, DropdownOption, Justify, Pad, PasswordInput,
    Row, Scroll, Slider, Switch, Text, TextInput, ThemeProvider, View, WrapMode,
};

use super::settings::{
    GAP, Picker, SCROLLBAR_ROOM, SELECT_WIDTH, body_height, content_width, label, section_title,
};
use super::theme::Scheme;
use super::{Fill, Named, truncate};
use crate::machines::{FolderUse, ImageJob, MachineText, Probe, VmField};
use crate::pairing::PairText;
use crate::vpn::{Peer, State, Vpn};
use crate::workspace::{FolderTarget, Workspace};
use cmdterm_remote::image;
use cmdterm_remote::keys::{AuthorizedKey, KeyOptions, PublicKey};

/// Room for the scroll bar right of the page.
fn page_width() -> f32 {
    content_width() - SCROLLBAR_ROOM
}
const BUTTON_WIDTH: f32 = 76.0;

fn page(name: &'static str, column: Column) -> impl View + use<> {
    Scroll::new()
        .label(name)
        .restoration_key(name)
        .scrollbar(true)
        .size(content_width(), body_height())
        // Room under the last item, so it does not touch the edge.
        .child(
            Pad::insets(EdgeInsets {
                bottom: 16.0,
                ..EdgeInsets::default()
            })
            .child(column),
        )
}

/// Text size of the fields and dropdowns in settings pages: the size of
/// the labels and buttons beside them.
pub(super) const INPUT_TEXT_SIZE: f32 = 13.0;
/// Height of a one-line (hint) text input at `INPUT_TEXT_SIZE`, for a
/// button beside one.
pub(super) const INPUT_HEIGHT: f32 = 30.0;

/// An outlined action button, the settings' medium emphasis.
fn button(name: impl Into<Cow<'static, str>>, display: &'static str) -> Button {
    Button::new(name)
        .display(display)
        .appearance(ButtonAppearance::Outline)
        .text_size(13.0)
        .width(super::text_button_width(display, 13.0).max(BUTTON_WIDTH))
        // As tall as the one-line fields it sits beside.
        .height(INPUT_HEIGHT)
}

/// A text-only button for Remove and Forget, which repeat down a list and
/// would crowd it with outlines.
fn quiet_button(name: impl Into<Cow<'static, str>>, display: &'static str) -> Button {
    button(name, display).appearance(ButtonAppearance::Ghost)
}

/// The × that removes one entry of a long list, named and explained by
/// its tooltip.
pub(super) fn remove_icon(name: String) -> Button {
    Button::new(name.clone())
        .display("×")
        .appearance(ButtonAppearance::Ghost)
        .width(REMOVE_WIDTH)
        .height(REMOVE_WIDTH)
        .text_size(16.0)
        .tooltip(name)
}

/// Side of [`remove_icon`].
const REMOVE_WIDTH: f32 = 28.0;

/// A row with a title and subtitle on the left and `controls` on the right.
fn item(
    scheme: &Scheme,
    title: String,
    subtitle: String,
    controls: Vec<Box<dyn View>>,
    width: f32,
) -> Row {
    // Buttons side by side keep a gap, so they read as separate buttons.
    let gaps = CONTROL_GAP * controls.len().saturating_sub(1) as f32;
    let mut buttons = Row::new().gap(CONTROL_GAP).align(Align::Center);
    for control in controls {
        buttons = buttons.child(control);
    }
    // Plain text, not a list row: the row does nothing itself, its buttons
    // do, so it reads as text and not as one more button. The subtitle
    // wraps rather than cutting what it says.
    let mut text = Column::new()
        .width(page_width() - width - gaps)
        .gap(2.0)
        .child(Text::new(truncate(&title, 48)).size(14.0));
    if !subtitle.is_empty() {
        text = text.child(ThemeProvider::new(
            scheme.muted_theme(),
            Text::new(subtitle).size(12.5).wrap(WrapMode::Word),
        ));
    }
    Row::new()
        .width(page_width())
        .align(Align::Center)
        .justify(Justify::SpaceBetween)
        .child(text)
        .child(buttons)
}

/// Space between the buttons at the end of an [`item`].
const CONTROL_GAP: f32 = 8.0;

/// One line of `text` in the terminal font on the dialog's surface.
fn mono_line(scheme: &Scheme, text: &str, family: Option<&str>, name: String) -> impl View + use<> {
    use schnellui::widgets::{TerminalCell, TerminalGrid, TerminalGridModel, TerminalGridPoint};
    let columns = text.chars().count().max(1);
    let mut model = TerminalGridModel::with_colors(columns, 1, scheme.ink, scheme.rail);
    for (column, ch) in text.chars().enumerate() {
        if let Some(cell) = model.cell_mut(TerminalGridPoint { row: 0, column }) {
            *cell = TerminalCell::new(ch.to_string(), scheme.ink, scheme.rail);
        }
    }
    let grid = TerminalGrid::new(model).font_size(13.0).label(name);
    match family {
        Some(family) => grid.font_family(family.to_owned()),
        None => grid,
    }
}

/// A key fingerprint in blocks of four after its algorithm, so two can be
/// compared by eye. Only for display; Copy copies the key itself.
pub(crate) fn grouped(fingerprint: &str) -> String {
    cmdterm_remote::keys::group_fingerprint(fingerprint)
}

/// The first two blocks of a fingerprint, which tell apart keys with the
/// same comment and match what the fingerprint line under them starts with.
fn short_fingerprint(fingerprint: &str) -> String {
    let digest = fingerprint.split_once(':').map_or(fingerprint, |(_, d)| d);
    grouped(&digest.chars().take(8).collect::<String>())
}

/// Muted text that breaks into lines at the page's width.
fn note<T: Into<std::borrow::Cow<'static, str>>>(scheme: &Scheme, text: T) -> impl View + use<T> {
    Column::new().width(page_width()).child(ThemeProvider::new(
        scheme.muted_theme(),
        Text::new(text).size(13.0).wrap(WrapMode::Word),
    ))
}

/// A dropdown that takes focus while it is open.
fn focused(scheme: &Scheme, dropdown: Dropdown, open: bool, focus: ComponentRef) -> Box<dyn View> {
    let theme = scheme.control_theme();
    if open {
        Box::new(ThemeProvider::new(theme, dropdown.with_ref(focus)))
    } else {
        Box::new(ThemeProvider::new(theme, dropdown))
    }
}

/// A labeled switch row.
/// A setting with a switch: the title, the note wrapped under it in full,
/// and the switch at the row's end. Notes are what a user decides by, so
/// they never end in an ellipsis.
fn switch(
    scheme: &Scheme,
    title: &'static str,
    subtitle: String,
    on: bool,
    toggle: impl Fn(bool) + 'static,
) -> Row {
    switch_at(scheme, 0.0, title, subtitle, on, toggle)
}

/// A switch row for a setting that only applies while the one above it is
/// on: indented under it, with its switch in the same column.
fn sub_switch(
    scheme: &Scheme,
    title: &'static str,
    subtitle: String,
    on: bool,
    toggle: impl Fn(bool) + 'static,
) -> Row {
    switch_at(scheme, SUB_INDENT, title, subtitle, on, toggle)
}

/// Indent of a setting under the one it depends on.
const SUB_INDENT: f32 = 16.0;

fn switch_at(
    scheme: &Scheme,
    indent: f32,
    title: &'static str,
    subtitle: String,
    on: bool,
    toggle: impl Fn(bool) + 'static,
) -> Row {
    switch_row(scheme, indent, true, title, subtitle, on, toggle)
}

fn switch_row(
    scheme: &Scheme,
    indent: f32,
    live: bool,
    title: &'static str,
    subtitle: String,
    on: bool,
    toggle: impl Fn(bool) + 'static,
) -> Row {
    // A setting with no effect yet keeps its switch's colors, so on reads
    // as on everywhere; only its title is muted.
    // A setting the settings search found shows its title in the accent.
    let title_theme = match super::settings::found_color(title) {
        Some(color) => schnellui::widgets::Theme {
            text: color,
            ..scheme.theme()
        },
        None if live => scheme.theme(),
        None => scheme.muted_theme(),
    };
    let switch_theme = scheme.switch_theme();
    let text_width = switch_row_width() - SWITCH_ROOM - ROW_PAD - indent;
    Row::new()
        .width(switch_row_width())
        .align(Align::Center)
        .justify(Justify::SpaceBetween)
        .child(
            Pad::insets(EdgeInsets {
                left: ROW_PAD + indent,
                right: ROW_END_PAD,
                top: 4.0,
                bottom: 4.0,
            })
            .child(
                Column::new()
                    .width(text_width)
                    .gap(2.0)
                    .child(found_title(title_theme, title))
                    .child(ThemeProvider::new(
                        scheme.muted_theme(),
                        Text::new(subtitle).size(12.5).wrap(WrapMode::Word),
                    )),
            ),
        )
        .child(Named(
            title.into(),
            ThemeProvider::new(switch_theme, Switch::new(on).on_toggle(toggle)),
        ))
}

/// A row with a title and a note over `slider`, which spans the row.
fn slider_row(scheme: &Scheme, title: &'static str, subtitle: String, slider: Slider) -> Column {
    let title_theme = match super::settings::found_color(title) {
        Some(color) => schnellui::widgets::Theme {
            text: color,
            ..scheme.theme()
        },
        None => scheme.theme(),
    };
    Column::new()
        .width(switch_row_width())
        .gap(2.0)
        .child(found_title(title_theme, title))
        .child(ThemeProvider::new(
            scheme.muted_theme(),
            Text::new(subtitle).size(12.5).wrap(WrapMode::Word),
        ))
        .child(ThemeProvider::new(
            scheme.switch_theme(),
            slider.fill().name(title),
        ))
}

/// The title of a switch or slider row: bold, and in a band when the user
/// went to it from the settings search, if the search found it.
fn found_title(theme: schnellui::widgets::Theme, title: &'static str) -> Box<dyn View> {
    if super::settings::found_color(title).is_some() {
        Box::new(super::settings::FoundMark::title(ThemeProvider::new(
            theme,
            Text::new(title).size(13.0).bold(),
        )))
    } else {
        Box::new(ThemeProvider::new(theme, Text::new(title).size(13.0)))
    }
}

/// Room at a row's end for its switch.
const SWITCH_ROOM: f32 = 56.0;
/// Width of a switch row: the page's, so switches end on the same edge as
/// the buttons of other rows.
fn switch_row_width() -> f32 {
    page_width()
}
/// Inset of a row's text. None: a row's text starts on the same edge as
/// the page's headings, notes and fields.
const ROW_PAD: f32 = 0.0;
/// Room between a switch row's text and its switch.
const ROW_END_PAD: f32 = 12.0;

/// Width of a field that holds a number, wide enough for its hint.
const NUMBER_FIELD_WIDTH: f32 = 180.0;

fn input(
    ws: &Workspace,
    field: MachineText,
    name: &'static str,
    value: String,
    width: f32,
) -> TextInput {
    let typed = ws.clone();
    // The section heading names the field, so its name shows only while
    // it is empty and the field keeps the height of the buttons beside it.
    TextInput::new(value)
        .text_size(INPUT_TEXT_SIZE)
        .hint(name)
        .height(INPUT_HEIGHT)
        .width(width)
        .on_input(move |value| typed.set_machine_text(field, value))
}

/// `field` with its hint in the dimmer placeholder color, so an empty field
/// does not read as filled in.
fn hinted(scheme: &Scheme, field: impl View + 'static) -> ThemeProvider {
    ThemeProvider::new(scheme.field_theme(), field)
}

/// The compute environments of the settings (`project` is `None`) or of
/// a project, with the fields that add one: `form` holds what was typed
/// and why the last Add was refused.
fn compute_section(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    project: Option<u64>,
    list: &[crate::state::ComputeEnv],
    form: (String, String, Option<String>),
) -> Column {
    let tr = ws.tr();
    let (name, location, error) = form;
    let owner = project.and_then(|id| {
        let inner = ws.borrow();
        let project = inner.state.project(id).filter(|p| p.owned())?;
        Some(project.env.label().to_owned())
    });
    let explained = match (owner, project) {
        (Some(machine), _) => (tr.compute_note_owner)(&machine),
        (None, Some(_)) => tr.compute_note_project.to_owned(),
        (None, None) => tr.compute_note_global.to_owned(),
    };
    column = column
        .child(section_title(tr.compute_title))
        .child(note(scheme, explained));
    if list.is_empty() {
        column = column.child(label(scheme, tr.no_project_folders));
    }
    for entry in list {
        let remove = ws.clone();
        let target = entry.name.clone();
        let subtitle = match entry.shell {
            None => entry.location.clone(),
            Some(shell) => {
                format!("{} ({})", entry.location, shell.id())
            }
        };
        column = column.child(item(
            scheme,
            entry.name.clone(),
            subtitle,
            vec![Box::new(
                remove_icon((tr.remove_named)(&entry.name))
                    .on_click(move || remove.remove_compute_env(project, &target)),
            )],
            REMOVE_WIDTH,
        ));
    }
    // The machines the app knows are one pick away; the fields under it
    // take any other location.
    let choices = ws.compute_choices(project);
    if !choices.is_empty() {
        let (open, focus) = {
            let inner = ws.borrow();
            (
                inner.settings_ui.picker == Some(Picker::ComputeMachine),
                inner.regions.settings_focus,
            )
        };
        let toggle = ws.clone();
        let mut menu = Dropdown::new(tr.compute_add_machine)
            .placeholder(tr.compute_add_machine)
            .min_width(SELECT_WIDTH)
            .text_size(INPUT_TEXT_SIZE)
            .open(open)
            .on_toggle(move || toggle.toggle_picker(Picker::ComputeMachine));
        for choice in choices {
            let pick = ws.clone();
            menu = menu.option(
                DropdownOption::new(choice.label(tr))
                    .on_select(move || pick.add_compute_choice(project, &choice)),
            );
        }
        column = column.child(focused(scheme, menu, open, focus));
    }
    let name_width = ((page_width() - BUTTON_WIDTH - GAP * 2.0) * 0.3).floor();
    let location_width = (page_width() - BUTTON_WIDTH - GAP * 2.0 - name_width).max(80.0);
    let add = ws.clone();
    column = column.child(
        Row::new()
            .gap(GAP)
            .align(Align::Center)
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::ComputeName,
                    tr.compute_name,
                    name,
                    name_width,
                ),
            ))
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::ComputeLocation,
                    tr.compute_location,
                    location,
                    location_width,
                ),
            ))
            .child(
                button(tr.compute_add_name, tr.compute_add)
                    .width(BUTTON_WIDTH)
                    .on_click(move || add.add_compute_env(project)),
            ),
    );
    if let Some(error) = error {
        column = column.child(label(scheme, error));
    }
    column
}

/// What was typed for a new compute environment, see [`compute_section`].
fn compute_form(ws: &Workspace) -> (String, String, Option<String>) {
    let inner = ws.borrow();
    let form = &inner.settings_ui.machines.form;
    (
        form.compute_name.clone(),
        form.compute_location.clone(),
        form.compute_error.clone(),
    )
}

pub fn remote_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (files, typing_address, typing_key, key_line, focus, probe, serving, listen, family, tr) = {
        let inner = ws.borrow();
        let ui = &inner.settings_ui.machines;
        (
            ui.files.clone(),
            ui.form.typing_address,
            ui.form.typing_key,
            ui.form.key_line.clone(),
            inner.regions.settings_focus,
            ui.probe.get(),
            inner.serving.as_ref().map(|s| s.bound),
            inner.settings.remote.listen.clone(),
            inner.settings.font_family.clone(),
            inner.tr,
        )
    };
    // The one field that keeps focus through a rebuild: the one typed in
    // last.
    let typing = ws.borrow().settings_ui.machines.pairing.typing;
    let focus_for = |field: Option<PairText>| (typing_address && typing == field).then_some(focus);
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);

    column = you_rows(ws, scheme, column, &files.book, focus_for);
    column = book_rows(ws, scheme, column, &files, &probe);
    column = add_rows(
        ws,
        scheme,
        column,
        &files,
        probe,
        family.as_deref(),
        focus_for,
    );
    column = join_rows(ws, scheme, column, serving, family.as_deref());

    // Other machines connecting to this one: off until the switch is on.
    column = column.child(
        Pad::insets(EdgeInsets {
            top: GAP / 2.0,
            ..EdgeInsets::default()
        })
        .child(section_title(tr.connections_here)),
    );
    let serve = ws.clone();
    // 0.0.0.0 is no address anyone dials; it means every interface.
    let shown = |address: &str| match address.rsplit_once(':') {
        Some(("0.0.0.0" | "[::]" | "::", port)) => (tr.any_address)(port),
        _ => address.to_owned(),
    };
    let status = match serving {
        Some(bound) => (tr.serving_on)(&shown(&bound.to_string())),
        None => (tr.serve_on)(&shown(&listen)),
    };
    column = column.child(switch(
        scheme,
        tr.serve_machine,
        status,
        serving.is_some(),
        move |on| serve.set_serving(on),
    ));
    // What connecting machines reach does nothing while nobody may
    // connect, so the section shows only once serving is on.
    if serving.is_some() {
        column = column.child(
            Pad::insets(EdgeInsets {
                top: GAP / 2.0,
                ..EdgeInsets::default()
            })
            .child(section_title(tr.when_machines_connect)),
        );
        let offer = ws.clone();
        let vms_note = if files.config.firecracker.is_some() {
            tr.offer_host_note
        } else {
            tr.offer_host_no_vms
        };
        column = column.child(switch(
            scheme,
            tr.offer_host,
            vms_note.to_owned(),
            files.config.offer_host,
            move |on| offer.set_offer_host(on),
        ));
        let share = ws.clone();
        column = column.child(switch(
            scheme,
            tr.share_projects,
            tr.share_projects_note.to_owned(),
            files.config.offer_host && files.config.share_projects,
            move |on| share.set_share_projects(on),
        ));
        let web_links = ws.clone();
        column = column.child(switch(
            scheme,
            tr.web_links_vm_only,
            tr.web_links_vm_only_note.to_owned(),
            files.config.web_links_vm_only,
            move |on| web_links.set_web_links_vm_only(on),
        ));
    }
    if let Some(error) = &files.config_error {
        column = column.child(label(scheme, (tr.error)(&truncate(error, 70))));
    }

    // What terminals on those machines may do with this machine's keys.
    column = column.child(section_title(tr.keys_on_machines));
    let (signing_on, agent_on) = ws.forwards_on();
    let signing = ws.clone();
    column = column.child(switch(
        scheme,
        tr.forward_signing,
        tr.forward_signing_note.to_owned(),
        signing_on,
        move |on| signing.set_forward_signing(on),
    ));
    let agent = ws.clone();
    column = column.child(switch(
        scheme,
        tr.forward_ssh_agent,
        tr.forward_ssh_agent_note.to_owned(),
        agent_on,
        move |on| agent.set_forward_ssh_agent(on),
    ));

    let compute = ws.borrow().settings.compute.clone();
    column = compute_section(ws, scheme, column, None, &compute, compute_form(ws));

    // Keys, machines trusted the old way and allowed keys: still there,
    // out of the way.
    let advanced = ws.borrow().settings_ui.machines.pairing.advanced;
    let toggle = ws.clone();
    let toggle_text = if advanced {
        tr.hide_advanced
    } else {
        tr.show_advanced
    };
    column = column.child(
        Pad::insets(EdgeInsets {
            top: GAP,
            ..EdgeInsets::default()
        })
        .child(
            quiet_button(toggle_text, toggle_text)
                .width(super::text_button_width(toggle_text, 13.0).max(BUTTON_WIDTH))
                .on_click(move || toggle.toggle_remote_advanced()),
        ),
    );
    if advanced {
        column = column.child(section_title(tr.advanced_title));
        column = own_key_row(ws, scheme, column, &files, family.as_deref());
        column = column.child(section_title(tr.trusted_by_key));
        column = column.child(note(scheme, tr.trusted_by_key_note));
        // Machines the book lists have their row above.
        let hosts: Vec<(String, PublicKey)> = (files.known_hosts.iter())
            .filter(|(address, key)| {
                files.book.resolve(address).is_none() && files.book.by_key(key).is_none()
            })
            .cloned()
            .collect();
        if hosts.is_empty() {
            column = column.child(label(scheme, tr.no_known_machines));
        }
        column = known_host_rows(ws, scheme, column, &hosts, &family);
        let trust = ws.clone();
        let address_empty = ws
            .borrow()
            .settings_ui
            .machines
            .form
            .address
            .trim()
            .is_empty();
        let trust_width = super::text_button_width(tr.trust_by_key, 13.0).max(BUTTON_WIDTH);
        column = column.child(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(GAP)
                .child(
                    Column::new()
                        .width(page_width() - trust_width - GAP)
                        .child(label(scheme, tr.trust_by_key_note)),
                )
                .child(
                    button(tr.add_machine, tr.trust_by_key)
                        .width(trust_width)
                        .disabled(address_empty)
                        .on_click(move || trust.probe_machine()),
                ),
        );
        column = allowed_key_rows(
            ws, scheme, column, &files, serving, key_line, typing_key, focus, &family,
        );
    }

    page(tr.section_remote, column)
}

/// A field of the page's own, see [`PairText`]: named `name`, with `hint`
/// shown while it is empty, and `submit` on Enter.
#[allow(clippy::too_many_arguments)]
fn pair_input(
    ws: &Workspace,
    scheme: &Scheme,
    field: PairText,
    name: &'static str,
    hint: String,
    value: String,
    width: f32,
    focus: Option<ComponentRef>,
    submit: impl Fn() + 'static,
) -> Box<dyn View> {
    let typed = ws.clone();
    let input = TextInput::new(value)
        .text_size(INPUT_TEXT_SIZE)
        .hint(hint)
        .height(INPUT_HEIGHT)
        .width(width)
        .on_input(move |value| typed.set_pair_text(field, value))
        .on_submit(submit);
    match focus {
        Some(focus) => Box::new(hinted(scheme, Named(name.into(), input.with_ref(focus)))),
        None => Box::new(hinted(scheme, Named(name.into(), input))),
    }
}

/// Text in the danger color, for what failed.
fn danger(scheme: &Scheme, text: String) -> impl View + use<> {
    Column::new().width(page_width()).child(ThemeProvider::new(
        schnellui::widgets::Theme {
            text: scheme.lanes[3],
            ..scheme.theme()
        },
        Text::new(text).size(13.0).wrap(WrapMode::Word),
    ))
}

/// You: what pairing means, the person's name and this machine's.
fn you_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    book: &cmdterm_remote::book::Book,
    focus_for: impl Fn(Option<PairText>) -> Option<ComponentRef>,
) -> Column {
    let tr = ws.tr();
    column = column.child(section_title(tr.you_title));
    column = column.child(note(scheme, tr.you_note));
    let (owner, this_name) = {
        let inner = ws.borrow();
        let pairing = &inner.settings_ui.machines.pairing;
        (
            pairing.owner.clone().unwrap_or_else(|| book.owner.clone()),
            pairing
                .this_name
                .clone()
                .unwrap_or_else(|| book.name.clone()),
        )
    };
    let half = ((page_width() - GAP) / 2.0).floor();
    let (save_owner, save_name) = (ws.clone(), ws.clone());
    column.child(
        Row::new()
            .width(page_width())
            .gap(GAP)
            .child(
                Column::new()
                    .width(half)
                    .gap(4.0)
                    .child(label(scheme, tr.owner_name))
                    .child(pair_input(
                        ws,
                        scheme,
                        PairText::Owner,
                        tr.owner_name,
                        tr.owner_name.to_owned(),
                        owner,
                        half,
                        focus_for(Some(PairText::Owner)),
                        move || save_owner.save_owner(),
                    )),
            )
            .child(
                Column::new()
                    .width(half)
                    .gap(4.0)
                    .child(label(scheme, tr.this_machine_name))
                    .child(pair_input(
                        ws,
                        scheme,
                        PairText::ThisName,
                        tr.this_machine_name,
                        book.this_name(),
                        this_name,
                        half,
                        focus_for(Some(PairText::ThisName)),
                        move || save_name.save_this_name(),
                    )),
            ),
    )
}

/// What a machine of the book is: its kind, with the account on a server.
fn kind_text(tr: &'static crate::i18n::Strings, machine: &cmdterm_remote::book::Machine) -> String {
    use cmdterm_remote::book::Kind;
    match (machine.kind, &machine.account) {
        (Kind::Desktop, _) => tr.kind_desktop.to_owned(),
        (Kind::Server, Some(account)) => (tr.kind_server_account)(account),
        (Kind::Server, None) => tr.kind_server.to_owned(),
        (Kind::Ssh, _) => tr.kind_ssh.to_owned(),
    }
}

/// Your machines: one row per machine of the book, desktops first, then
/// servers and SSH hosts, and after them the machines projects wait for
/// but this one does not trust.
fn book_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    files: &crate::machines::MachineFiles,
    probe: &Probe,
) -> Column {
    use crate::machines::{Reach, Trouble};
    use cmdterm_remote::book::Kind;
    let tr = ws.tr();
    column = column.child(section_title(tr.your_machines));
    column = column.child(note(scheme, tr.your_machines_note));
    let mut machines: Vec<&cmdterm_remote::book::Machine> = files.book.machines.iter().collect();
    let rank = |kind: Kind| match kind {
        Kind::Desktop => 0,
        Kind::Server => 1,
        Kind::Ssh => 2,
    };
    machines.sort_by(|a, b| {
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut untrusted: Vec<String> = {
        let inner = ws.borrow();
        let projects = (inner.state.projects.iter())
            .filter_map(|project| crate::machines::remote_address(&project.env));
        (inner.state.waiting.iter())
            .map(|w| w.address.as_str())
            .chain(projects)
            .map(|address| cmdterm_remote::jump::split(address).1)
            .filter(|address| !files.known_hosts.iter().any(|(known, _)| known == address))
            .filter(|address| files.book.resolve(address).is_none())
            .map(str::to_owned)
            .collect()
    };
    untrusted.sort();
    untrusted.dedup();
    if machines.is_empty() && untrusted.is_empty() {
        column = column.child(label(scheme, tr.no_machines));
    }
    let reach = ws.borrow().settings_ui.machines.reach.get();
    let armed = ws.borrow().settings_ui.machines.forget_armed.clone();
    // The buttons fit their words, which are longer in German.
    let action_width = |text: &str| super::text_button_width(text, 13.0).max(BUTTON_WIDTH);
    let (open_width, session_width, remove_width) = (
        action_width(tr.open),
        action_width(tr.session),
        action_width(tr.remove).max(action_width(tr.remove_confirm)),
    );
    let actions_width = open_width + session_width + remove_width + CONTROL_GAP * 2.0;
    for (index, machine) in machines.into_iter().enumerate() {
        // A little more room between machines than inside one.
        if index > 0 {
            column = column.child(Fill::new(1.0, 4.0, schnellui::scene::Color::TRANSPARENT));
        }
        let name = machine.name.clone();
        let remote = machine.kind != Kind::Ssh;
        let mut subtitle = kind_text(tr, machine);
        if !machine.addresses.is_empty() {
            subtitle.push_str(" · ");
            subtitle.push_str(&machine.addresses.join(", "));
        }
        let (open, session, remove) = (ws.clone(), ws.clone(), ws.clone());
        let (home, session_name, remove_name) = (machine.home(), name.clone(), name.clone());
        // Checks go by the address locations carry.
        let checked = cmdterm_env::RemoteTarget::new(&name).address;
        let found = match reach.get(&checked) {
            Some(Reach::Trouble(trouble)) if remote => Some(trouble.clone()),
            _ => None,
        };
        let is_armed = armed.as_deref() == Some(format!("book:{name}").as_str());
        let mut buttons = Row::new().align(Align::Center).gap(CONTROL_GAP).child(
            button((tr.open_on)(&name), tr.open)
                .width(open_width)
                .on_click(move || open.open_project_at(&home)),
        );
        if remote {
            buttons = buttons.child(
                button((tr.session_on)(&name), tr.session)
                    .width(session_width)
                    .disabled(found.is_some())
                    .on_click(move || session.open_session_on(&session_name)),
            );
        }
        // Quiet on every row; the second click it asks for is outlined.
        let remove_button = if is_armed {
            button((tr.remove_confirm_named)(&name), tr.remove_confirm)
        } else {
            quiet_button((tr.remove_named)(&name), tr.remove)
        };
        buttons = buttons.child(
            remove_button
                .width(remove_width)
                .on_click(move || remove.remove_machine_clicked(&remove_name)),
        );
        let about = Column::new()
            .width(page_width() - actions_width - CONTROL_GAP)
            .gap(2.0)
            .child(Text::new(name.clone()).size(14.0).ellipsis())
            .child(ThemeProvider::new(
                scheme.muted_theme(),
                Text::new(subtitle).size(12.5).wrap(WrapMode::Word),
            ));
        column = column.child(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(CONTROL_GAP)
                .justify(Justify::SpaceBetween)
                .child(about)
                .child(buttons),
        );
        // What the check on opening the page found, in the danger color
        // when it keeps this machine from working.
        if remote {
            let status = match (reach.get(&checked), &found) {
                (_, Some(trouble)) => trouble.short(tr),
                (Some(Reach::Online), None) => tr.machine_online.to_owned(),
                _ => tr.machine_checking.to_owned(),
            };
            column = column.child(if found.is_some() {
                Box::new(danger(scheme, status)) as Box<dyn View>
            } else {
                Box::new(Column::new().width(page_width()).child(ThemeProvider::new(
                    scheme.muted_theme(),
                    Text::new(status).size(12.5).wrap(WrapMode::Word),
                )))
            });
        }
        if is_armed {
            let note = if machine.kind == Kind::Desktop {
                tr.remove_desktop_note
            } else {
                tr.remove_machine_note
            };
            column = column.child(label(scheme, note(&name)));
        }
        // A machine that does not let this one in has no projects to show.
        if !remote
            || matches!(
                found,
                Some(Trouble::Changed(_) | Trouble::Refused(_) | Trouble::Untrusted)
            )
        {
            continue;
        }
        let fuse = ws.clone();
        let fused = name.clone();
        column = column.child(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(GAP)
                .child(Named(
                    (tr.fuse_named)(&name).into(),
                    ThemeProvider::new(
                        scheme.switch_theme(),
                        Switch::new(machine.projects)
                            .on_toggle(move |on| fuse.set_machine_projects(&fused, on)),
                    ),
                ))
                .child(label(scheme, tr.show_projects)),
        );
        if machine.projects
            && let Some(shared) = ws.fused_shared(&name)
        {
            column = column.child(label(
                scheme,
                match shared {
                    0 => tr.shares_none.to_owned(),
                    count => (tr.shares_projects)(count),
                },
            ));
        }
    }
    untrusted_rows(ws, scheme, column, untrusted, probe)
}

/// Machines that projects wait for but this one does not trust (any
/// more): the way to fetch their key and trust them.
fn untrusted_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    untrusted: Vec<String>,
    probe: &Probe,
) -> Column {
    let tr = ws.tr();
    for address in untrusted {
        let trust = ws.clone();
        let target = address.clone();
        let trust_width = super::text_button_width(tr.trust_machine, 13.0).max(BUTTON_WIDTH);
        // While its key is fetched or shown under the address field, that
        // is the one way to trust it.
        // A fetch the machine turned away: say so, and Trust… waits.
        let busy = matches!(
            &probe,
            Probe::Failed { address: fetched, error } if *fetched == address
                && matches!(crate::machines::Trouble::of(error), Some(crate::machines::Trouble::Busy(_)))
        );
        let probed = match &probe {
            Probe::Fetching(fetched) => *fetched == address,
            Probe::Unknown {
                address: fetched, ..
            }
            | Probe::Failed {
                address: fetched, ..
            } => *fetched == address,
            _ => false,
        };
        let mut row = Row::new()
            .width(page_width())
            .align(Align::Center)
            .justify(Justify::SpaceBetween)
            .gap(CONTROL_GAP)
            .child(
                Column::new()
                    .width(page_width() - trust_width - CONTROL_GAP)
                    .gap(2.0)
                    .child(Text::new(address.clone()).size(14.0).ellipsis())
                    .child(ThemeProvider::new(
                        schnellui::widgets::Theme {
                            text: scheme.lanes[3],
                            ..scheme.theme()
                        },
                        Text::new(if busy {
                            tr.machine_busy
                        } else {
                            tr.waiting_untrusted
                        })
                        .size(12.5)
                        .wrap(WrapMode::Word),
                    )),
            );
        if !probed || busy {
            row = row.child(
                button((tr.trust_machine_named)(&address), tr.trust_machine)
                    .width(trust_width)
                    .disabled(busy)
                    .on_click(move || trust.compare_machine_key(&target)),
            );
        }
        column = column.child(row);
    }
    column
}

/// Add a machine: pairing with a code, single sign-on on a server, and
/// SSH hosts.
fn add_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    files: &crate::machines::MachineFiles,
    probe: Probe,
    family: Option<&str>,
    focus_for: impl Fn(Option<PairText>) -> Option<ComponentRef>,
) -> Column {
    use crate::pairing::PairJob;
    let tr = ws.tr();
    let (address, code, ssh, ssh_error, job) = {
        let inner = ws.borrow();
        let ui = &inner.settings_ui.machines;
        (
            ui.form.address.clone(),
            ui.pairing.code.clone(),
            ui.pairing.ssh.clone(),
            ui.pairing.ssh_error.clone(),
            ui.pairing.job.get(),
        )
    };
    column = column.child(section_title(tr.add_a_machine));
    column = column.child(note(scheme, tr.add_machine_note));
    let own_width = super::text_button_width(tr.pair_own, 13.0).max(BUTTON_WIDTH);
    let join_width = super::text_button_width(tr.join_server, 13.0).max(BUTTON_WIDTH);
    let code_width = 160.0;
    let address_width = page_width() - code_width - GAP / 2.0;
    let (own, join) = (ws.clone(), ws.clone());
    let typed = ws.clone();
    // Enter pairs nothing: whether the other machine is the user's own is
    // theirs to say, with one of the two buttons.
    let address_field = TextInput::new(address)
        .text_size(INPUT_TEXT_SIZE)
        .hint(tr.machine_address)
        .height(INPUT_HEIGHT)
        .width(address_width)
        .on_input(move |value| typed.set_pair_address(value));
    let address_view: Box<dyn View> = match focus_for(None) {
        Some(focus) => Box::new(hinted(scheme, address_field.with_ref(focus))),
        None => Box::new(hinted(scheme, address_field)),
    };
    column = column.child(
        Row::new()
            .width(page_width())
            .align(Align::Center)
            .gap(GAP / 2.0)
            .child(address_view)
            .child(pair_input(
                ws,
                scheme,
                PairText::Code,
                tr.pairing_code,
                tr.pairing_code.to_owned(),
                code,
                code_width,
                focus_for(Some(PairText::Code)),
                || {},
            )),
    );
    // Two buttons, since only the user knows whether the other machine is
    // their own.
    column = column.child(
        Row::new()
            .align(Align::Center)
            .gap(GAP / 2.0)
            .child(
                button(tr.pair_own, tr.pair_own)
                    .width(own_width)
                    .disabled(job.busy())
                    .on_click(move || own.pair_machine(true)),
            )
            .child(
                button(tr.join_server, tr.join_server)
                    .width(join_width)
                    .disabled(job.busy())
                    .on_click(move || join.pair_machine(false)),
            ),
    );
    column = column.child(note(scheme, tr.pair_kinds_note));
    // What pairing or the login is doing.
    let cancel_button = |name: &'static str| {
        let cancel = ws.clone();
        button(name, tr.cancel)
            .width(BUTTON_WIDTH)
            .on_click(move || cancel.cancel_pair_job())
    };
    match &job {
        PairJob::Idle => {}
        PairJob::Pairing(address) => {
            column = column.child(label(scheme, (tr.pairing_with)(address)))
        }
        PairJob::Asking(address) => column = column.child(label(scheme, (tr.sso_asking)(address))),
        PairJob::Paired(name) => column = column.child(label(scheme, (tr.paired_with)(name))),
        PairJob::LoggedIn { name, account } => {
            column = column.child(label(scheme, (tr.logged_in)(name, account)));
        }
        PairJob::Failed(error) => column = column.child(danger(scheme, error.clone())),
        PairJob::TrustFirst(_) => {}
        PairJob::Prompt { url, code } => {
            let copy = ws.clone();
            let copied = code.clone();
            let copy_width = super::text_button_width(tr.copy_code, 13.0).max(BUTTON_WIDTH);
            column = column
                .child(label(scheme, (tr.sso_prompt)(url, code)))
                .child(mono_line(scheme, code, family, (tr.code_named)(code)))
                .child(
                    Row::new()
                        .gap(GAP)
                        .child(
                            button(tr.copy_code, tr.copy_code)
                                .width(copy_width)
                                .on_click(move || copy.copy_login_code(copied.clone())),
                        )
                        .child(cancel_button(tr.cancel_login)),
                );
        }
    }
    // A login that waits for the server's key to be trusted: the fetched
    // key with Trust and log in.
    let login_key = match (&job, &probe) {
        (PairJob::TrustFirst(waiting), Probe::Unknown { address, key }) if waiting == address => {
            Some((address.clone(), grouped(&key.fingerprint())))
        }
        _ => None,
    };
    match login_key {
        Some((address, fingerprint)) => {
            let trust = ws.clone();
            let trust_width = super::text_button_width(tr.trust_and_login, 13.0).max(BUTTON_WIDTH);
            column = column.child(
                Column::new()
                    .width(page_width())
                    .gap(GAP / 2.0)
                    .child(label(scheme, (tr.compare_key)(&address)))
                    .child(mono_line(
                        scheme,
                        &fingerprint,
                        family,
                        (tr.server_key_named)(&address, &fingerprint),
                    ))
                    .child(
                        Row::new()
                            .gap(GAP)
                            .child(
                                button((tr.trust_and_login_named)(&address), tr.trust_and_login)
                                    .width(trust_width)
                                    .on_click(move || trust.trust_and_login()),
                            )
                            .child(cancel_button(tr.cancel)),
                    ),
            );
        }
        None => column = column.child(probe_view(ws, scheme, probe)),
    }
    // Single sign-on, for servers that offer it.
    let login = ws.clone();
    let login_width = super::text_button_width(tr.sso_login, 13.0).max(BUTTON_WIDTH);
    column = column.child(
        Row::new()
            .width(page_width())
            .align(Align::Center)
            .gap(GAP)
            .child(
                Column::new()
                    .width(page_width() - login_width - GAP)
                    .child(label(scheme, tr.sso_note)),
            )
            .child(
                quiet_button(tr.sso_login, tr.sso_login)
                    .width(login_width)
                    .disabled(job.busy())
                    .on_click(move || login.login_with_sso()),
            ),
    );

    // SSH hosts, with the ones ~/.ssh/config names that are not added yet.
    column = column.child(section_title(tr.add_ssh_title));
    let add = ws.clone();
    let add_submit = ws.clone();
    let add_width = super::text_button_width(tr.add, 13.0).max(BUTTON_WIDTH);
    column = column.child(
        Row::new()
            .width(page_width())
            .align(Align::Center)
            .gap(GAP / 2.0)
            .child(pair_input(
                ws,
                scheme,
                PairText::Ssh,
                tr.ssh_destination,
                tr.ssh_destination.to_owned(),
                ssh,
                page_width() - add_width - GAP / 2.0,
                focus_for(Some(PairText::Ssh)),
                move || add_submit.add_ssh_machine(None),
            ))
            .child(
                button(tr.add_ssh, tr.add)
                    .width(add_width)
                    .on_click(move || add.add_ssh_machine(None)),
            ),
    );
    if let Some(error) = ssh_error {
        column = column.child(danger(scheme, error));
    }
    let suggested: Vec<&String> = (files.ssh_hosts.iter())
        .filter(|host| {
            !files.book.machines.iter().any(|m| {
                m.kind == cmdterm_remote::book::Kind::Ssh && m.addresses.first() == Some(*host)
            })
        })
        .take(12)
        .collect();
    if !suggested.is_empty() {
        column = column.child(label(scheme, tr.ssh_from_config));
        for chunk in suggested.chunks(4) {
            let mut row = Row::new().gap(CONTROL_GAP).align(Align::Center);
            for host in chunk {
                let add = ws.clone();
                let target = (*host).clone();
                row = row.child(
                    quiet_button((tr.add_ssh_named)(host), "")
                        .display((*host).clone())
                        .width(super::text_button_width(host, 13.0).max(BUTTON_WIDTH))
                        .on_click(move || add.add_ssh_machine(Some(&target))),
                );
            }
            column = column.child(row);
        }
    }
    column
}

/// Let another device join: the pairing code this machine shows, and the
/// addresses to type with it.
fn join_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    serving: Option<SocketAddr>,
    family: Option<&str>,
) -> Column {
    use schnellui::widgets::{TerminalCell, TerminalGrid, TerminalGridModel, TerminalGridPoint};
    let tr = ws.tr();
    let (shown, error) = {
        let inner = ws.borrow();
        let pairing = &inner.settings_ui.machines.pairing;
        (pairing.shown.clone(), pairing.code_error.clone())
    };
    column = column.child(section_title(tr.join_title));
    let Some(shown) = shown.filter(|_| serving.is_some()) else {
        column = column.child(note(scheme, tr.join_note));
        let show = ws.clone();
        column = column.child(
            button(tr.show_code, tr.show_code)
                .width(super::text_button_width(tr.show_code, 13.0).max(BUTTON_WIDTH))
                .on_click(move || show.show_pairing_code()),
        );
        if let Some(error) = error {
            column = column.child(danger(scheme, error));
        }
        return column;
    };
    // Large, in the terminal font, where 0 and O differ, since it is read
    // off this screen and typed on another.
    let columns = shown.code.chars().count().max(1);
    let mut model = TerminalGridModel::with_colors(columns, 1, scheme.ink, scheme.rail);
    for (index, ch) in shown.code.chars().enumerate() {
        if let Some(cell) = model.cell_mut(TerminalGridPoint {
            row: 0,
            column: index,
        }) {
            *cell = TerminalCell::new(ch.to_string(), scheme.ink, scheme.rail);
        }
    }
    let grid = TerminalGrid::new(model)
        .font_size(26.0)
        .label((tr.code_named)(&shown.code));
    let grid: Box<dyn View> = match family {
        Some(family) => Box::new(grid.font_family(family.to_owned())),
        None => Box::new(grid),
    };
    column = column.child(grid).child(note(scheme, tr.code_note));
    let addresses = match serving {
        Some(bound) => {
            let vpn: Vec<std::net::IpAddr> = (ws.borrow().settings_ui.machines.vpn.get().networks)
                .iter()
                .filter_map(|network| network.this.as_ref())
                .flat_map(|peer| peer.ips.iter().copied())
                .collect();
            crate::served::reachable_addresses(bound, &vpn)
        }
        None => Vec::new(),
    };
    if !addresses.is_empty() {
        column = column.child(label(scheme, (tr.code_addresses)(&addresses.join(", "))));
    }
    let cancel = ws.clone();
    column.child(
        button(tr.cancel_code, tr.cancel)
            .width(BUTTON_WIDTH)
            .on_click(move || cancel.cancel_pairing_code()),
    )
}

/// This machine's key fingerprint with Copy key.
fn own_key_row(
    ws: &Workspace,
    scheme: &Scheme,
    column: Column,
    files: &crate::machines::MachineFiles,
    family: Option<&str>,
) -> Column {
    let tr = ws.tr();
    let fingerprint = files
        .own_key
        .as_ref()
        .map(|k| grouped(&k.fingerprint()))
        .unwrap_or_default();
    let copy = ws.clone();
    let copy_width = super::text_button_width(tr.copy_key_short, 13.0).max(BUTTON_WIDTH * 1.4);
    // The fingerprint is set in the terminal font, where 0 and O or 1, l
    // and I differ, because people compare it by eye.
    column.child(
        Row::new()
            .width(page_width())
            .align(Align::Center)
            .child(
                Column::new()
                    .width(page_width() - copy_width)
                    .gap(4.0)
                    .child(Text::new(tr.your_key).size(13.0))
                    .child(mono_line(
                        scheme,
                        &fingerprint,
                        family,
                        (tr.your_key_named)(&fingerprint),
                    )),
            )
            .child(
                button(tr.copy_key_short, tr.copy_key_short)
                    .width(copy_width)
                    .on_click(move || copy.copy_own_key()),
            ),
    )
}

/// The rows of machines `known_hosts` trusts that the book does not list.
fn known_host_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    hosts: &[(String, PublicKey)],
    family: &Option<String>,
) -> Column {
    let tr = ws.tr();
    let reach = ws.borrow().settings_ui.machines.reach.get();
    let waiting_for: Vec<String> = (ws.borrow().state.waiting.iter())
        .map(|w| w.address.clone())
        .collect();
    // The buttons fit their words, which are longer in German.
    let action_width = |text: &str| super::text_button_width(text, 13.0).max(BUTTON_WIDTH);
    let (open_width, session_width, forget_width) = (
        action_width(tr.open)
            .max(action_width(tr.try_again))
            .max(action_width(tr.check_again)),
        action_width(tr.session).max(action_width(tr.copy_key_short)),
        action_width(tr.forget).max(action_width(tr.forget_confirm)),
    );
    let forget_armed = ws.borrow().settings_ui.machines.forget_armed.clone();
    let actions_width = open_width + session_width + forget_width + CONTROL_GAP * 2.0;
    for (address, key) in hosts {
        let open = ws.clone();
        let session = ws.clone();
        let forget = ws.clone();
        let fuse = ws.clone();
        let location = format!("cmdterm://{address}/~/");
        let target = address.clone();
        let session_target = address.clone();
        let fused = address.clone();
        // What the check on opening the page found, in the danger color
        // when it keeps this machine from working.
        let found = match reach.get(address) {
            Some(crate::machines::Reach::Trouble(trouble)) => Some(trouble.clone()),
            _ => None,
        };
        let (status, trouble) = match reach.get(address) {
            Some(crate::machines::Reach::Online) => (tr.machine_online.to_owned(), false),
            Some(crate::machines::Reach::Trouble(trouble)) => (trouble.short(tr), true),
            Some(crate::machines::Reach::Checking) | None => {
                (tr.machine_checking.to_owned(), false)
            }
        };
        let status = if ws.fused_unreachable(address) && !trouble {
            tr.fused_unreachable.to_owned()
        } else {
            status
        };
        let status_theme = if trouble {
            schnellui::widgets::Theme {
                text: scheme.lanes[3],
                ..scheme.theme()
            }
        } else {
            scheme.muted_theme()
        };
        // Plain text, not a list row: the row itself does nothing, its
        // buttons do. The fingerprint under it is set like "Your key
        // fingerprint" on the other machine, to compare the two by eye.
        let about = Column::new()
            .width(page_width() - actions_width - CONTROL_GAP)
            .child(Text::new(address.clone()).size(14.0).ellipsis());
        // The status has the page's whole width under the row, so a longer
        // one, as in German, does not wrap beside the buttons.
        let status_line = Column::new().width(page_width()).child(ThemeProvider::new(
            status_theme,
            Text::new(status).size(12.5).wrap(WrapMode::Word),
        ));
        let fingerprint = grouped(&key.fingerprint());
        // A project that failed to open here waits on this row: Try
        // again opens it instead of the blank Open.
        let waiting = waiting_for.contains(address).then(|| {
            let retry = ws.clone();
            let target = address.clone();
            button((tr.try_again_named)(address), tr.try_again)
                .width(open_width)
                .on_click(move || {
                    retry.retry_open(&target);
                })
        });
        use crate::machines::Trouble;
        // While the check finds trouble, the row offers what fixes it in
        // place of buttons that could only fail.
        let check = ws.clone();
        let busy = matches!(found, Some(Trouble::Busy(_)));
        let check_button = || {
            button((tr.check_again_named)(address), tr.check_again)
                .width(open_width)
                .disabled(busy)
                .on_click(move || check.check_machines())
        };
        let open_button = match (waiting, &found) {
            (Some(retry), _) => Some(retry),
            (None, Some(Trouble::Changed(_))) => None,
            (None, Some(_)) => Some(check_button()),
            (None, None) => Some(
                button((tr.open_on)(address), tr.open)
                    .width(open_width)
                    .on_click(move || open.open_project_at(&location)),
            ),
        };
        let second = match &found {
            Some(Trouble::Refused(_)) => {
                let copy = ws.clone();
                Some(
                    button((tr.copy_key_for)(address), tr.copy_key_short)
                        .width(session_width)
                        .on_click(move || copy.copy_own_key()),
                )
            }
            Some(Trouble::Changed(_)) => None,
            _ => Some(
                button((tr.session_on)(address), tr.session)
                    .width(session_width)
                    .disabled(found.is_some())
                    .on_click(move || session.open_session_on(&session_target)),
            ),
        };
        let armed = forget_armed.as_deref() == Some(address.as_str());
        // Quiet on every row; the second click it asks for is outlined.
        let forget_button = if armed {
            button((tr.forget_confirm_named)(address), tr.forget_confirm)
        } else {
            quiet_button((tr.forget_named)(address), tr.forget)
        }
        .width(forget_width)
        .on_click(move || forget.forget_machine_clicked(&target));
        let mut row = Row::new()
            .width(page_width())
            .align(Align::Center)
            .gap(CONTROL_GAP)
            .justify(Justify::SpaceBetween)
            .child(about);
        let mut buttons = Row::new().align(Align::Center).gap(CONTROL_GAP);
        if let Some(open_button) = open_button {
            buttons = buttons.child(open_button);
        }
        if let Some(second) = second {
            buttons = buttons.child(second);
        }
        row = row.child(buttons.child(forget_button));
        column = column.child(row).child(status_line);
        column = column.child(mono_line(
            scheme,
            &fingerprint,
            family.as_deref(),
            (tr.key_fingerprint_named)(address, &fingerprint),
        ));
        // The key it shows now, set like the trusted one above to
        // compare the two.
        if let Some(Trouble::Changed(new)) = &found
            && !new.is_empty()
        {
            let new = grouped(new);
            column = column.child(ThemeProvider::new(
                schnellui::widgets::Theme {
                    text: scheme.lanes[3],
                    ..scheme.theme()
                },
                Text::new(tr.key_now).size(12.5),
            ));
            column = column.child(mono_line(
                scheme,
                &new,
                family.as_deref(),
                (tr.key_now_named)(address, &new),
            ));
        }
        // What to do about the trouble, under the row.
        let help = if armed {
            Some((tr.forget_confirm_note)(address))
        } else {
            match &found {
                Some(Trouble::Changed(_)) => Some(tr.changed_help.to_owned()),
                Some(Trouble::Refused(_)) => Some(tr.refused_help.to_owned()),
                _ => None,
            }
        };
        if let Some(help) = help {
            column = column.child(Column::new().width(page_width()).child(ThemeProvider::new(
                scheme.muted_theme(),
                Text::new(help).size(12.5).wrap(WrapMode::Word),
            )));
        }
        // The switch says what it does beside it, like the switches under
        // an allowed key. A machine that does not let this one in has no
        // projects to show.
        if matches!(
            found,
            Some(Trouble::Changed(_) | Trouble::Refused(_) | Trouble::Untrusted)
        ) {
            continue;
        }
        column = column.child(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(GAP)
                .child(Named(
                    (tr.fuse_named)(address).into(),
                    ThemeProvider::new(
                        scheme.switch_theme(),
                        Switch::new(ws.is_fused(address))
                            .on_toggle(move |on| fuse.set_fused(&fused, on)),
                    ),
                ))
                .child(label(scheme, tr.show_projects)),
        );
        if ws.is_fused(address) {
            column = column.child(
                Column::new().width(page_width()).child(ThemeProvider::new(
                    scheme.muted_theme(),
                    Text::new(match ws.fused_shared(address) {
                        Some(0) => tr.shares_none.to_owned(),
                        Some(count) => (tr.shares_projects)(count),
                        None => tr.shares_asking.to_owned(),
                    })
                    .size(12.5)
                    .wrap(WrapMode::Word),
                )),
            );
        }
    }
    column
}

/// The keys allowed to connect to this machine, and the field to allow one.
#[allow(clippy::too_many_arguments)]
fn allowed_key_rows(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    files: &crate::machines::MachineFiles,
    serving: Option<SocketAddr>,
    key_line: String,
    typing_key: bool,
    focus: ComponentRef,
    family: &Option<String>,
) -> Column {
    let tr = ws.tr();
    let forget_armed = ws.borrow().settings_ui.machines.forget_armed.clone();
    // Keys that may connect to this machine.
    column = column.child(section_title(tr.allowed_keys));
    // Keys can be allowed ahead of time, but they do nothing until the
    // switch above is on, so the section says so.
    if serving.is_none() {
        column = column.child(label(scheme, tr.allowed_keys_not_serving));
    }
    if files.allowed.is_empty() {
        column = column.child(label(scheme, tr.no_allowed_keys));
    }
    for entry in &files.allowed {
        // Two keys of one user often share their comment, so the short id
        // tells them apart, on screen and in the buttons' names.
        let shared = !entry.comment.is_empty()
            && (files.allowed.iter())
                .filter(|other| other.comment == entry.comment)
                .nth(1)
                .is_some();
        let short = short_fingerprint(&entry.key.fingerprint());
        let title = if entry.comment.is_empty() {
            short
        } else if shared {
            format!("{} ({short})", entry.comment)
        } else {
            entry.comment.clone()
        };
        let options = entry.options;
        let host = files.config.host_for(&options);
        let projects = files.config.projects_for(&options);
        let mut flags = Vec::new();
        if !host {
            flags.push(tr.vms_only);
        }
        if options != KeyOptions::default() {
            flags.push(tr.key_own_settings);
        }
        let remove = ws.clone();
        let key = entry.key.clone();
        // A removed key's machine cannot connect until it is pasted again,
        // so the first click asks.
        let armed = forget_armed.as_deref() == Some(format!("key:{}", key.fingerprint()).as_str());
        let remove_width = super::text_button_width(tr.remove_confirm, 13.0).max(BUTTON_WIDTH);
        let remove_button = if armed {
            button((tr.remove_confirm_named)(&title), tr.remove_confirm)
        } else {
            quiet_button((tr.remove_named)(&title), tr.remove)
        };
        // A key with settings of its own gets Defaults beside Remove.
        let mut controls: Vec<Box<dyn View>> = Vec::new();
        let mut controls_width = remove_width;
        if options != KeyOptions::default() {
            let reset = ws.clone();
            let key = entry.key.clone();
            let defaults_width = super::text_button_width(tr.key_defaults, 13.0).max(BUTTON_WIDTH);
            controls.push(Box::new(
                button((tr.key_defaults_named)(&title), tr.key_defaults)
                    .width(defaults_width)
                    .on_click(move || reset.reset_key_options(&key)),
            ));
            controls_width += defaults_width;
        }
        controls.push(Box::new(
            remove_button
                .width(remove_width)
                .on_click(move || remove.remove_allowed_clicked(&key)),
        ));
        let mut block = Column::new().width(page_width()).gap(4.0);
        block = block.child(item(
            scheme,
            title.clone(),
            if armed {
                tr.remove_key_note.to_owned()
            } else {
                flags.join(" · ")
            },
            controls,
            controls_width,
        ));
        let fingerprint = grouped(&entry.key.fingerprint());
        block = block.child(mono_line(
            scheme,
            &fingerprint,
            family.as_deref(),
            (tr.key_fingerprint_named)(&title, &fingerprint),
        ));
        block = block.child(key_options(ws, scheme, entry, &title, host, projects));
        // A little more room between keys than inside one.
        column =
            column
                .child(block)
                .child(Fill::new(1.0, 2.0, schnellui::scene::Color::TRANSPARENT));
    }
    let (allow, only) = (ws.clone(), ws.clone());
    // Two buttons say what the key gets, so no switch holds a choice for a
    // key not yet pasted.
    let allow_width = super::text_button_width(tr.allow_vms_only, 13.0).max(BUTTON_WIDTH * 1.4);
    let allow_all_width = super::text_button_width(tr.allow, 13.0).max(BUTTON_WIDTH * 2.0);
    let no_key = key_line.trim().is_empty();
    column = column.child(
        Row::new()
            .width(page_width())
            .align(Align::Center)
            .gap(GAP / 2.0)
            .child({
                let field = input(
                    ws,
                    MachineText::KeyLine,
                    tr.key_to_allow,
                    key_line,
                    page_width() - allow_all_width - allow_width - GAP,
                );
                // Typing rebuilds the page when the Allow buttons turn on
                // or off, and the field keeps focus through it.
                let view: Box<dyn View> = if typing_key {
                    Box::new(hinted(scheme, field.with_ref(focus)))
                } else {
                    Box::new(hinted(scheme, field))
                };
                view
            })
            // Without a key the buttons are disabled; the note under the
            // row says to paste a key first.
            .child(
                button(tr.allow, tr.allow)
                    .disabled(no_key)
                    .width(allow_all_width)
                    .height(INPUT_HEIGHT)
                    .on_click(move || {
                        allow.set_allow_vm_only(false);
                        allow.allow_key();
                    }),
            )
            .child(
                button(tr.allow_vms_only, tr.allow_vms_only)
                    .appearance(ButtonAppearance::Outline)
                    .disabled(no_key)
                    .width(allow_width)
                    .height(INPUT_HEIGHT)
                    .on_click(move || {
                        only.set_allow_vm_only(true);
                        only.allow_key();
                        only.set_allow_vm_only(false);
                    }),
            ),
    );
    // With no key yet, the line above the field already says to paste one.
    if no_key && !files.allowed.is_empty() {
        column = column.child(note(scheme, tr.paste_key_first));
    }
    column = column.child(note(scheme, tr.vms_only_note));

    column
}

/// The switches under an allowed key: whether it gets the host's shell and
/// this machine's projects. They show what the key gets now; flipping one
/// gives the key a setting of its own, which "Defaults" takes back.
fn key_options(
    ws: &Workspace,
    scheme: &Scheme,
    entry: &AuthorizedKey,
    title: &str,
    host: bool,
    projects: bool,
) -> Row {
    let tr = ws.tr();
    let set_host = ws.clone();
    let set_projects = ws.clone();
    let host_key = entry.key.clone();
    let projects_key = entry.key.clone();
    // Each switch with its label in a column of its own width, so the
    // switches of every key line up.
    let column = page_width() / 3.0;
    Row::new()
        .width(page_width())
        .align(Align::Center)
        .child(
            Row::new()
                .width(column)
                .align(Align::Center)
                .gap(GAP / 2.0)
                .child(Named(
                    (tr.key_host_named)(title).into(),
                    ThemeProvider::new(
                        scheme.switch_theme(),
                        Switch::new(host).on_toggle(move |on| set_host.set_key_host(&host_key, on)),
                    ),
                ))
                .child(label(scheme, tr.key_host)),
        )
        .child(
            Row::new()
                .width(column)
                .align(Align::Center)
                .gap(GAP / 2.0)
                .child(Named(
                    (tr.key_projects_named)(title).into(),
                    ThemeProvider::new(
                        scheme.switch_theme(),
                        Switch::new(projects)
                            .on_toggle(move |on| set_projects.set_key_projects(&projects_key, on)),
                    ),
                ))
                .child(label(scheme, tr.key_projects)),
        )
}

/// What fetching a server's key found, with the buttons that act on it.
fn probe_view(ws: &Workspace, scheme: &Scheme, probe: Probe) -> Box<dyn View> {
    let tr = ws.tr();
    let family = ws.borrow().settings.font_family.clone();
    let dismiss = ws.clone();
    let cancel = move |text: &'static str| {
        button(text, text)
            .width(BUTTON_WIDTH)
            .on_click(move || dismiss.dismiss_probe())
    };
    match probe {
        Probe::Idle => Box::new(Column::new()),
        Probe::Fetching(address) => Box::new(label(scheme, (tr.fetching_key)(&address))),
        Probe::Unknown { address, key } => {
            let trust = ws.clone();
            Box::new(
                Column::new()
                    .width(page_width())
                    .gap(GAP / 2.0)
                    .child(label(scheme, (tr.compare_key)(&address)))
                    .child(mono_line(
                        scheme,
                        &grouped(&key.fingerprint()),
                        family.as_deref(),
                        (tr.server_key_named)(&address, &grouped(&key.fingerprint())),
                    ))
                    .child(
                        Row::new()
                            .gap(GAP)
                            .child(
                                button((tr.trust_named)(&address), tr.trust)
                                    .width(BUTTON_WIDTH)
                                    .on_click(move || trust.trust_probed()),
                            )
                            .child(cancel(tr.cancel)),
                    ),
            )
        }
        Probe::Trusted(address) => Box::new(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(GAP)
                .child(label(scheme, (tr.already_trusted)(&address)))
                .child(cancel(tr.ok)),
        ),
        Probe::Changed {
            address,
            fingerprint,
        } => Box::new(
            Column::new()
                .width(page_width())
                .gap(GAP / 2.0)
                .child(label(scheme, (tr.key_changed)(&address)))
                .child(label(scheme, fingerprint))
                .child(cancel(tr.ok)),
        ),
        Probe::Failed { address, error } => {
            // The address is in the field above, so the error leaves it out.
            // The client's error names it, in one of two forms.
            let long = format!("could not connect to {address}: ");
            let short = format!("{address}: ");
            let error = error
                .strip_prefix(&long)
                .or_else(|| error.strip_prefix(&short))
                .unwrap_or(&error);
            // "Connection refused (os error 111)": the code says nothing
            // the words do not.
            let error = crate::machines::without_os_error(error);
            // A reason the app knows reads in the app's words.
            let words = crate::machines::Trouble::of(error).map(|trouble| trouble.short(tr));
            let error = words.as_deref().unwrap_or(error);
            Box::new(
                Column::new()
                    .width(page_width())
                    .gap(GAP / 2.0)
                    // In the danger color, so it reads as a failure and
                    // not as one more note.
                    .child(ThemeProvider::new(
                        schnellui::widgets::Theme {
                            text: scheme.lanes[3],
                            ..scheme.theme()
                        },
                        Text::new((tr.connect_failed)(&truncate(error, 80)))
                            .size(13.0)
                            .wrap(WrapMode::Word),
                    ))
                    .child(cancel(tr.dismiss)),
            )
        }
    }
}

/// The VPN networks page: per VPN this machine's address with a button to
/// serve it there, and the peers with buttons to open a project on them.
pub fn vpn_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (scan, known_hosts, probe, serving, tr) = {
        let inner = ws.borrow();
        let ui = &inner.settings_ui.machines;
        (
            ui.vpn.get(),
            ui.files.known_hosts.clone(),
            ui.probe.get(),
            inner.serving.as_ref().map(|s| s.bound),
            inner.tr,
        )
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    let rescan = ws.clone();
    let status = if scan.scanning { tr.vpn_scanning } else { "" };
    // A heading like the other pages', with the scan beside it.
    column = column.child(
        Row::new()
            .width(page_width())
            .justify(Justify::SpaceBetween)
            .align(Align::End)
            .child(section_title(tr.section_vpn))
            .child(
                // While a scan runs the button says so, rather than
                // only greying out.
                button(
                    tr.vpn_scan,
                    if scan.scanning {
                        tr.vpn_scan_running
                    } else {
                        tr.vpn_scan_again
                    },
                )
                .width(BUTTON_WIDTH * 1.5)
                .disabled(scan.scanning)
                .on_click(move || rescan.refresh_vpn()),
            ),
    );
    if !status.is_empty() {
        column = column.child(label(scheme, status));
    }
    let mut missing = Vec::new();
    for network in &scan.networks {
        let name = network.vpn.name();
        match &network.state {
            State::Missing => {
                missing.push(name);
                continue;
            }
            State::Down(why) => {
                column = column.child(label(scheme, (tr.vpn_down)(name, &truncate(why, 60))));
                continue;
            }
            State::Up => {}
        }
        column = column.child(label(scheme, name));
        if let Some(this) = &network.this {
            column = column.child(this_machine_row(ws, this, serving));
        }
        if network.peers.is_empty() {
            column = column.child(label(scheme, tr.vpn_no_peers));
        }
        for peer in &network.peers {
            column = column.child(peer_row(ws, network.vpn, peer, &known_hosts));
        }
        if network.vpn == Vpn::Nebula {
            column = column.child(note(scheme, tr.vpn_nebula_note));
        }
    }
    if !missing.is_empty() {
        column = column.child(label(scheme, (tr.vpn_missing)(&missing.join(", "))));
    }
    column = column.child(probe_view(ws, scheme, probe));
    column = column.child(note(scheme, tr.vpn_note));
    page(tr.section_vpn, column)
}

/// This machine on a VPN, with a button that serves it on that address.
fn this_machine_row(ws: &Workspace, this: &Peer, serving: Option<SocketAddr>) -> Row {
    let tr = ws.tr();
    let scheme = ws.borrow().scheme;
    let addresses: Vec<String> = this.ips.iter().map(ToString::to_string).collect();
    let ip = this.ips.iter().find(|ip| ip.is_ipv4()).or(this.ips.first());
    let served_here = serving.is_some_and(|bound| this.ips.contains(&bound.ip()));
    let subtitle = match serving {
        Some(bound) if served_here => (tr.serving_on)(&bound.to_string()),
        _ => addresses.join(", "),
    };
    let mut controls: Vec<Box<dyn View>> = Vec::new();
    if let Some(&ip) = ip {
        let serve = ws.clone();
        controls.push(Box::new(
            button((tr.vpn_serve_named)(&ip.to_string()), tr.vpn_serve)
                .width(BUTTON_WIDTH)
                .disabled(served_here)
                .on_click(move || serve.serve_on_vpn(ip)),
        ));
    }
    item(
        scheme,
        (tr.vpn_this_machine)(&this.name),
        subtitle,
        controls,
        BUTTON_WIDTH,
    )
}

/// A peer with its SSH button and a Remote button, which trusts the
/// peer's key first when it is not trusted yet.
fn peer_row(ws: &Workspace, vpn: Vpn, peer: &Peer, known_hosts: &[(String, PublicKey)]) -> Row {
    let tr = ws.tr();
    let scheme = ws.borrow().scheme;
    let address = peer.address().unwrap_or_default();
    let mut subtitle = address.clone();
    match peer.online {
        Some(true) => subtitle = format!("{subtitle} · {}", tr.online),
        Some(false) => subtitle = format!("{subtitle} · {}", tr.offline),
        None => {}
    }
    if let Some(os) = &peer.os {
        subtitle = format!("{subtitle} · {os}");
    }
    let mut controls: Vec<Box<dyn View>> = Vec::new();
    if let Some(name) = peer.location_name() {
        let open = ws.clone();
        let location = format!("{}://{name}/~/", vpn.scheme());
        controls.push(Box::new(
            button((tr.ssh_named)(&peer.name), tr.ssh)
                .width(BUTTON_WIDTH)
                .on_click(move || open.open_project_at(&location)),
        ));
        let remote_host = if address.contains(':') {
            format!("[{address}]")
        } else {
            address.clone()
        };
        let target = cmdterm_env::RemoteTarget::new(&remote_host).address;
        let remote: Box<dyn View> = if known_hosts.iter().any(|(known, _)| *known == target) {
            let open = ws.clone();
            let location = format!("cmdterm://{target}/~/");
            Box::new(
                button((tr.remote_named)(&peer.name), tr.remote)
                    .width(BUTTON_WIDTH)
                    .on_click(move || open.open_project_at(&location)),
            )
        } else {
            let trust = ws.clone();
            Box::new(
                button((tr.trust_named)(&target), tr.trust)
                    .width(BUTTON_WIDTH)
                    .on_click(move || trust.trust_vpn_peer(&target)),
            )
        };
        controls.push(remote);
    }
    item(
        scheme,
        peer.name.clone(),
        subtitle,
        controls,
        BUTTON_WIDTH * 2.0,
    )
}

pub fn vm_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (files, form, vm_name, jobs, advanced, armed, tr) = {
        let inner = ws.borrow();
        let ui = &inner.settings_ui.machines;
        (
            ui.files.clone(),
            VmField::ALL.map(|f| ui.form.vm_text(f).to_owned()),
            ui.form.vm_name.clone(),
            ui.jobs.get(),
            ui.advanced,
            ui.armed,
            inner.tr,
        )
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    if !files.kvm {
        column = column.child(label(scheme, tr.no_kvm));
    }

    // Ready-made images.
    column = column.child(section_title(tr.ready_made_vms));
    for preset in &image::PRESETS {
        let built = files.built.contains(&preset.name);
        let job = jobs.get(preset.name);
        let running = matches!(job, Some(ImageJob::Running(_)));
        let armed = armed == Some(preset.name) && !running;
        let status = match job {
            Some(ImageJob::Running(step)) => step.clone(),
            Some(ImageJob::Failed(error)) => (tr.failed_with)(error),
            _ if built => (tr.image_ready)(preset.summary),
            _ => preset.summary.to_owned(),
        };
        let build = ws.clone();
        let open = ws.clone();
        let location = format!("vm://{}/~/", preset.name);
        let name = preset.name;
        // The name stays while the label turns to Start, so focus stays on
        // the button between the two presses.
        let (action, action_name) = if built {
            (tr.rebuild, (tr.rebuild_image)(preset.title))
        } else {
            (tr.set_up, (tr.set_up_image)(preset.title))
        };
        let action = if armed { tr.start_set_up } else { action };
        // An image that is not built yet has nothing to open, so its row
        // only offers to set it up, in the column where Open goes.
        let start = button(action_name, action)
            .width(BUTTON_WIDTH)
            .disabled(running || !files.missing_tools.is_empty())
            .on_click(move || build.arm_or_build_image(name));
        // Armed, Start is the committing action and Cancel the way back.
        let start = if armed {
            start.appearance(ButtonAppearance::Solid)
        } else {
            start
        };
        let mut controls: Vec<Box<dyn View>> = vec![Box::new(start)];
        if armed {
            let disarm = ws.clone();
            controls.push(Box::new(
                button((tr.cancel_set_up)(preset.title), tr.cancel)
                    .width(BUTTON_WIDTH)
                    .on_click(move || disarm.disarm_image()),
            ));
        } else if built {
            controls.push(Box::new(
                button((tr.open_on)(preset.name), tr.open)
                    .width(BUTTON_WIDTH)
                    .disabled(running || !files.kvm)
                    .on_click(move || open.open_project_at(&location)),
            ));
        }
        let width = BUTTON_WIDTH * controls.len() as f32;
        column = column.child(item(
            scheme,
            preset.title.to_owned(),
            status,
            controls,
            width,
        ));
        // What the second press does, in full under the row, which would
        // cut a sentence this long.
        if armed {
            column = column.child(label(scheme, tr.set_up_explained));
        }
    }
    if !files.missing_tools.is_empty() {
        column = column.child(label(
            scheme,
            (tr.install_first)(&files.missing_tools.join(", ")),
        ));
    }
    column = column.child(label(
        scheme,
        if files.user_network {
            tr.vms_have_network
        } else {
            tr.vms_without_network
        },
    ));

    // Local VMs.
    if let Some(fc) = &files.config.firecracker {
        column = column.child(section_title(tr.local_vms));
        if files.vms.is_empty() {
            column = column.child(label(scheme, tr.no_local_vms));
        }
        for vm in &files.vms {
            let open = ws.clone();
            let delete = ws.clone();
            let location = format!("vm://{}/~/", vm.name);
            let name = vm.name.clone();
            let mut status = if vm.running { tr.running } else { tr.stopped }.to_owned();
            if let Some(image) = &vm.image {
                status = format!("{status} · {image}");
            }
            column = column.child(item(
                scheme,
                vm.name.clone(),
                status,
                vec![
                    Box::new(
                        button((tr.open_on)(&vm.name), tr.open)
                            .width(BUTTON_WIDTH)
                            .on_click(move || open.open_project_at(&location)),
                    ),
                    Box::new(
                        button((tr.delete_disk_of)(&vm.name), tr.reset)
                            .width(BUTTON_WIDTH)
                            .disabled(vm.running)
                            .tooltip(tr.reset_note)
                            .on_click(move || delete.delete_local_vm(&name)),
                    ),
                ],
                BUTTON_WIDTH * 2.0,
            ));
        }
        let open = ws.clone();
        let enter = ws.clone();
        column = column.child(
            Row::new()
                .width(page_width())
                .align(Align::Center)
                .gap(GAP)
                .child(hinted(
                    scheme,
                    input(
                        ws,
                        MachineText::VmName,
                        tr.vm_name,
                        vm_name,
                        page_width() - BUTTON_WIDTH - GAP,
                    )
                    .on_submit(move || enter.open_new_vm()),
                ))
                .child(
                    button(tr.open_vm, tr.open)
                        .width(BUTTON_WIDTH)
                        .on_click(move || open.open_new_vm()),
                ),
        );
        column = column.child(label(scheme, tr.vm_name_note));
        let stop = ws.clone();
        let any_running = files.vms.iter().any(|vm| vm.running);
        column = column.child(
            button(tr.stop_vms, tr.stop_vms)
                .disabled(!any_running)
                .on_click(move || stop.stop_local_vms()),
        );
        column = column.child(label(
            scheme,
            (tr.vm_disks_in)(&truncate(&fc.state_dir.display().to_string(), 60)),
        ));
    }

    // The firecracker section of server.json, for images made by hand.
    let toggle = ws.clone();
    // A disclosure, as the host groups are: the arrow says whether the
    // fields show, and the label is the name in both states, so the
    // settings rebuild gives focus back to it and a voice command that
    // says what it reads reaches it.
    let shown = format!(
        "{} {}",
        if advanced { "▾" } else { "▸" },
        tr.advanced_settings
    );
    column = column.child(
        button(tr.advanced_settings, tr.advanced_settings)
            .display(shown)
            .on_click(move || toggle.toggle_advanced_vm_settings()),
    );
    if advanced {
        // Each field keeps its name beside it: a hint alone leaves a filled
        // field a bare number.
        let name_width = 210.0;
        for (field, value) in VmField::ALL.into_iter().zip(form) {
            column = column.child(
                Row::new()
                    .width(page_width())
                    .gap(GAP / 2.0)
                    .align(Align::Center)
                    .child(
                        Row::new()
                            .width(name_width)
                            .child(Text::new(tr.vm_field(field)).size(13.0)),
                    )
                    // The name beside the field is its accessible name too;
                    // its hint says what goes in it.
                    .child(hinted(
                        scheme,
                        super::Named(
                            tr.vm_field(field).into(),
                            input(
                                ws,
                                MachineText::Vm(field),
                                tr.vm_field_hints[field as usize],
                                value,
                                // A number needs no path's width.
                                if matches!(
                                    field,
                                    crate::machines::VmField::Vcpus
                                        | crate::machines::VmField::MemMib
                                        | crate::machines::VmField::IdleSecs
                                ) {
                                    NUMBER_FIELD_WIDTH
                                } else {
                                    page_width() - name_width - GAP / 2.0
                                },
                            ),
                        ),
                    )),
            );
        }
        // The notes say what the fields do, so they come before the button
        // that saves them.
        for line in tr.vm_notes {
            column = column.child(label(scheme, *line));
        }
        let save = ws.clone();
        column = column.child(
            button(tr.save_vm_settings, tr.save_vm_settings)
                .on_click(move || save.save_vm_settings()),
        );
    }
    page(tr.section_vms, column)
}

/// "Changes apply to terminals started afterwards", and while the active
/// worktree runs in a sandbox, the button that starts its terminals again
/// so they pick the changes up.
fn apply_note(ws: &Workspace, scheme: &Scheme) -> Box<dyn View> {
    // The restart button shows once a sandbox setting changed, so it is
    // never offered when restarting would change nothing.
    let (sandboxed, tr) = {
        let inner = ws.borrow();
        let changed = inner
            .settings_ui
            .sandbox_applied
            .as_ref()
            .is_some_and(|applied| *applied != inner.settings.sandbox);
        (
            changed && inner.active_key().is_some() && inner.active_runtime() == Runtime::Sandbox,
            inner.tr,
        )
    };
    // Room above, so the note reads as about the whole page and not as
    // part of the last group.
    let spaced = |view: Box<dyn View>| -> Box<dyn View> {
        Box::new(
            Pad::insets(EdgeInsets {
                top: GAP / 2.0,
                ..EdgeInsets::default()
            })
            .child(view),
        )
    };
    if !sandboxed {
        return spaced(Box::new(label(scheme, tr.sandbox_note)));
    }
    let restart = ws.clone();
    spaced(Box::new(
        Row::new()
            .width(page_width())
            .justify(Justify::SpaceBetween)
            .align(Align::Center)
            .child(label(scheme, tr.sandbox_note))
            .child(
                button(tr.restart_terminals, tr.restart_terminals)
                    .tooltip(tr.restart_terminals_hint)
                    .height(28.0)
                    .on_click(move || restart.restart_active_terminals()),
            ),
    ))
}

/// The runtimes a dropdown offers, with their names.
fn runtime_choices(tr: &crate::i18n::Strings) -> [(Runtime, &'static str); 3] {
    [
        (Runtime::Host, tr.run_on_host),
        (Runtime::Devcontainer, tr.run_in_devcontainer),
        (Runtime::Sandbox, tr.run_in_sandbox),
    ]
}

/// The Sandboxing page: where worktrees run unless their project chooses,
/// the devcontainer engine and the sandbox's network. Its paths and hosts
/// have their own pages. Nothing on it belongs to one project; the Project
/// page holds what does.
pub fn sandbox_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (engine, sandbox, runtime, picker, focus, tr) = {
        let inner = ws.borrow();
        (
            inner.settings.container_engine.clone(),
            inner.settings.sandbox.clone(),
            inner.settings.default_runtime,
            inner.settings_ui.picker,
            inner.regions.settings_focus,
            inner.tr,
        )
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);

    // Where worktrees the app opens for the first time run.
    column = column
        .child(section_title(tr.setup_runtime))
        .child(note(scheme, tr.default_runtime_note));
    let open = picker == Some(Picker::Runtime);
    let toggle = ws.clone();
    let mut dropdown = Dropdown::new(tr.setup_runtime)
        .min_width(SELECT_WIDTH)
        .text_size(INPUT_TEXT_SIZE)
        .open(open)
        .on_toggle(move || toggle.toggle_picker(Picker::Runtime));
    for (choice, title) in runtime_choices(tr) {
        let pick = ws.clone();
        dropdown = dropdown.option(
            DropdownOption::new(title)
                .selected(runtime == choice)
                .on_select(move || pick.pick_default_runtime(choice)),
        );
    }
    column = column.child(focused(scheme, dropdown, open, focus));
    if cfg!(windows) && runtime == Runtime::Sandbox {
        column = column.child(label(scheme, tr.setup_sandbox_note_windows));
    }

    // Devcontainer engine. An engine settings.json names other than docker
    // or podman shows as its own option.
    column = column.child(section_title(tr.container_engine));
    let open = picker == Some(Picker::ContainerEngine);
    let toggle = ws.clone();
    let mut dropdown = Dropdown::new(tr.container_engine)
        .min_width(SELECT_WIDTH)
        .text_size(INPUT_TEXT_SIZE)
        .open(open)
        .on_toggle(move || toggle.toggle_picker(Picker::ContainerEngine));
    let custom = engine
        .clone()
        .filter(|e| !matches!(e.as_str(), "docker" | "podman"));
    for (choice, title) in [
        (None, Cow::Borrowed(tr.automatic)),
        (Some("docker".to_owned()), Cow::Borrowed("docker")),
        (Some("podman".to_owned()), Cow::Borrowed("podman")),
    ]
    .into_iter()
    .chain(custom.map(|c| (Some(c.clone()), Cow::Owned(c))))
    {
        let pick = ws.clone();
        let selected = engine == choice;
        dropdown = dropdown.option(
            DropdownOption::new(title)
                .selected(selected)
                .on_select(move || pick.pick_container_engine(choice.as_deref())),
        );
    }
    column = column.child(focused(scheme, dropdown, open, focus));

    // Sandbox.
    column = column.child(section_title(tr.section_sandbox));
    let network = ws.clone();
    column = column.child(switch(
        scheme,
        tr.sandbox_network,
        tr.sandbox_network_note.to_owned(),
        sandbox.network,
        move |on| network.set_sandbox_network(on),
    ));
    if sandbox.network {
        let restrict = ws.clone();
        column = column.child(sub_switch(
            scheme,
            tr.sandbox_restrict,
            tr.sandbox_restrict_note.to_owned(),
            sandbox.restrict_network,
            move |on| restrict.set_sandbox_restrict_network(on),
        ));
    }

    if sandbox.network && !sandbox.restrict_network {
        let host = ws.clone();
        column = column.child(sub_switch(
            scheme,
            tr.sandbox_host_network,
            tr.sandbox_host_network_note.to_owned(),
            sandbox.host_network,
            move |on| host.set_sandbox_host_network(on),
        ));
    }

    if sandbox.network && sandbox.restrict_network {
        let intercept = ws.clone();
        column = column.child(sub_switch(
            scheme,
            tr.sandbox_intercept_tls,
            tr.sandbox_intercept_tls_note.to_owned(),
            sandbox.intercept_tls,
            move |on| intercept.set_sandbox_intercept_tls(on),
        ));
    }

    let gui = ws.clone();
    column = column.child(switch(
        scheme,
        tr.sandbox_gui,
        tr.sandbox_gui_note.to_owned(),
        sandbox.gui,
        move |on| gui.set_sandbox_gui(on),
    ));
    // Only bubblewrap keeps sandboxes from the sound server.
    if cfg!(target_os = "linux") {
        let sound = ws.clone();
        column = column.child(switch(
            scheme,
            tr.sandbox_sound,
            tr.sandbox_sound_note.to_owned(),
            sandbox.sound,
            move |on| sound.set_sandbox_sound(on),
        ));
    }

    // How much memory a sandboxed terminal may hold.
    let gib = crate::memory::total_memory().map(|total| {
        total as f64 * f64::from(sandbox.memory_percent) / 100.0 / (1u64 << 30) as f64
    });
    let memory = ws.clone();
    column = column.child(slider_row(
        scheme,
        tr.sandbox_memory,
        (tr.sandbox_memory_note)(sandbox.memory_percent, gib),
        Slider::new(
            f32::from(sandbox.memory_percent),
            f32::from(crate::machines::SANDBOX_MEMORY_MIN),
            100.0,
        )
        .step(5.0)
        .on_change(move |value| memory.set_sandbox_memory_percent(value.round() as u8)),
    ));

    // How sandboxes reach container engines.
    column = column.child(section_title(tr.sandbox_engines));
    let open = picker == Some(Picker::SandboxEngines);
    let toggle = ws.clone();
    let mut dropdown = Dropdown::new(tr.sandbox_engines)
        .min_width(SELECT_WIDTH)
        .text_size(INPUT_TEXT_SIZE)
        .open(open)
        .on_toggle(move || toggle.toggle_picker(Picker::SandboxEngines));
    for (choice, title) in [
        (EngineAccess::Passthrough, tr.engines_passthrough),
        (EngineAccess::Sidecar, tr.engines_sidecar),
        (EngineAccess::Off, tr.engines_off),
    ] {
        let pick = ws.clone();
        dropdown = dropdown.option(
            DropdownOption::new(title)
                .selected(sandbox.engines == choice)
                .on_select(move || pick.set_sandbox_engines(choice)),
        );
    }
    column = column.child(focused(scheme, dropdown, open, focus));
    match sandbox.engines {
        // Passthrough lets containers out of the sandbox, so its note is a
        // warning, not a muted aside.
        EngineAccess::Passthrough => {
            // A boxed callout with a warning-colored edge, so it does not
            // read as one more muted note.
            column = column.child(
                schnellui::widgets::Panel::new()
                    .width(page_width())
                    .insets(EdgeInsets {
                        left: 12.0,
                        right: 10.0,
                        top: 8.0,
                        bottom: 8.0,
                    })
                    .surface(scheme.warning_surface())
                    .outline(scheme.lanes[1])
                    .rail(scheme.lanes[1])
                    .child(
                        Row::new()
                            .gap(8.0)
                            .align(Align::Start)
                            .child(
                                schnellui_icons_md::MdIcon::outlined(
                                    "warning",
                                    schnellui_icons_md::outlined::ICON_WARNING,
                                )
                                .size(18.0)
                                .color(scheme.lanes[1]),
                            )
                            .child(ThemeProvider::new(
                                schnellui::widgets::Theme {
                                    text: scheme.ink,
                                    ..scheme.theme()
                                },
                                engine_warning(ws, tr, sandbox.engines_acknowledged),
                            )),
                    ),
            );
        }
        EngineAccess::Sidecar => {
            column = column.child(label(scheme, tr.sandbox_sidecar_note));
            column = column.child(section_title(tr.sidecar_engine));
            let open = picker == Some(Picker::SidecarEngine);
            let toggle = ws.clone();
            let mut dropdown = Dropdown::new(tr.sidecar_engine)
                .min_width(SELECT_WIDTH)
                .text_size(INPUT_TEXT_SIZE)
                .open(open)
                .on_toggle(move || toggle.toggle_picker(Picker::SidecarEngine));
            for (choice, title) in [
                (SidecarEngine::Podman, tr.sidecar_podman),
                (SidecarEngine::Docker, tr.sidecar_docker),
            ] {
                let pick = ws.clone();
                dropdown = dropdown.option(
                    DropdownOption::new(title)
                        .selected(sandbox.sidecar.engine == choice)
                        .on_select(move || pick.set_sidecar_engine(choice)),
                );
            }
            column = column.child(focused(scheme, dropdown, open, focus));
        }
        EngineAccess::Off => {}
    }
    column = column.child(apply_note(ws, scheme));
    if !cmdterm_env::SandboxKind::native().limits_reads() {
        column = column.child(label(scheme, tr.sandbox_windows_note));
    }
    page(tr.section_sandboxing, column)
}

/// Whether `host` can be added: a host pattern with a domain, an address or
/// `localhost`, not yet in `hosts`. A bare word is more likely a search.
fn addable(host: &str, hosts: &[String]) -> bool {
    cmdterm_env::valid_host_pattern(host)
        && (host.contains('.') || host.contains(':') || host == "localhost")
        && !hosts.iter().any(|known| known == host)
}

/// The Hosts page under Sandboxing: the hosts a sandbox limited to allowed
/// hosts may reach.
pub fn sandbox_hosts_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (sandbox, host, removed, filtering, flipped, focus, tr) = {
        let inner = ws.borrow();
        (
            inner.settings.sandbox.clone(),
            inner.settings_ui.machines.form.sandbox_host.clone(),
            inner.settings_ui.machines.form.removed_host.clone(),
            inner.settings_ui.machines.form.filtering_hosts,
            inner.settings_ui.machines.form.flipped_host_groups.clone(),
            inner.regions.settings_focus,
            inner.tr,
        )
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    if !(sandbox.network && sandbox.restrict_network) {
        column = column.child(label(scheme, tr.sandbox_hosts_inactive));
    }
    // What is typed to add a host also narrows the list, so a long list
    // shows whether a host is already in it.
    let needle = host.trim().trim_start_matches("*.").to_ascii_lowercase();
    let shown: Vec<&String> = sandbox
        .allowed_hosts
        .iter()
        .filter(|entry| needle.is_empty() || entry.to_ascii_lowercase().contains(&needle))
        .collect();
    // Grouped as the host setup offers them, then the user's own, each
    // sorted by domain so example.com and *.example.com sit together.
    let mut groups: Vec<(&'static str, Vec<&String>)> = HOST_GROUPS
        .iter()
        .map(|group| {
            let hosts = shown
                .iter()
                .copied()
                .filter(|host| group.hosts.contains(&host.as_str()))
                .collect();
            ((tr.host_group)(group.id), hosts)
        })
        .collect();
    let own: Vec<&String> = shown
        .iter()
        .copied()
        .filter(|host| !HOST_GROUPS.iter().any(|g| g.hosts.contains(&host.as_str())))
        .collect();
    groups.push((tr.hosts_added_by_you, own));
    for (_, hosts) in &mut groups {
        hosts.sort_by_cached_key(|entry| {
            let bare = entry.trim_start_matches("*.");
            (bare.to_ascii_lowercase(), entry.len())
        });
    }
    // The heading holds the shortcut to common hosts; adding one comes
    // next, before a list that can run long.
    let choose = ws.clone();
    column = column.child(
        Row::new()
            .width(page_width())
            .justify(Justify::SpaceBetween)
            .align(Align::End)
            .child(section_title(
                match (shown.len(), sandbox.allowed_hosts.len()) {
                    (_, 0) => tr.sandbox_allowed_hosts.to_owned(),
                    (shown, all) if shown < all => {
                        format!(
                            "{} ({})",
                            tr.sandbox_allowed_hosts,
                            (tr.count_of)(shown, all)
                        )
                    }
                    (_, all) => format!("{} ({all})", tr.sandbox_allowed_hosts),
                },
            ))
            .child(
                button(tr.choose_hosts, tr.choose_hosts_open)
                    .appearance(ButtonAppearance::Outline)
                    .height(28.0)
                    .text_size(12.5)
                    .on_click(move || choose.open_host_setup()),
            ),
    );
    let add = ws.clone();
    let add_width = 120.0;
    let can_add = addable(host.trim(), &sandbox.allowed_hosts);
    // The field spans the page until there is a host to add.
    let field_width = page_width() - if can_add { add_width + GAP / 2.0 } else { 0.0 };
    column = column.child(
        Row::new()
            .width(page_width())
            .gap(GAP / 2.0)
            .align(Align::Center)
            .child({
                let field = input(
                    ws,
                    MachineText::SandboxHost,
                    tr.sandbox_host,
                    host.clone(),
                    field_width,
                );
                // Enter adds the host while Add host shows.
                let enter = add.clone();
                let field = if can_add {
                    field.on_submit(move || enter.add_sandbox_host())
                } else {
                    field
                };
                let view: Box<dyn View> = if filtering {
                    Box::new(hinted(scheme, field.with_ref(focus)))
                } else {
                    Box::new(hinted(scheme, field))
                };
                view
            })
            .child({
                // Typing rebuilds the page, so the button follows the field:
                // it shows only for a host pattern not yet in the list.
                let view: Box<dyn View> = if can_add {
                    Box::new(
                        button(tr.add_host, tr.add_host)
                            .appearance(ButtonAppearance::Solid)
                            .width(add_width)
                            .height(INPUT_HEIGHT)
                            .on_click(move || add.add_sandbox_host()),
                    )
                } else {
                    // Nothing, and no gap before it: the field ends where
                    // the rows below it end.
                    Box::new(schnellui::widgets::Stack::new().size(0.0, INPUT_HEIGHT))
                };
                view
            })
            .gap(if can_add { GAP / 2.0 } else { 0.0 }),
    );
    // A bare word filters only; say so, since the field also adds.
    if !needle.is_empty()
        && !can_add
        && !sandbox
            .allowed_hosts
            .iter()
            .any(|known| known == host.trim())
    {
        column = column.child(label(scheme, tr.sandbox_host_bare));
    }
    if shown.is_empty() && !needle.is_empty() {
        column = column.child(label(scheme, (tr.sandbox_host_none)(host.trim())));
    }
    let rule = super::theme::mix(scheme.rail, scheme.line, 128);
    let own_group = HOST_GROUPS.len();
    for (index, (title, hosts)) in groups.into_iter().enumerate() {
        if hosts.is_empty() {
            continue;
        }
        // The common groups start closed, so the page opens short; the
        // user's own hosts start open. A search opens every group.
        let open = !needle.is_empty() || ((index == own_group) != flipped.contains(&index));
        let toggle = ws.clone();
        // While searching, the count says how many of the group match.
        let total = sandbox
            .allowed_hosts
            .iter()
            .filter(|host| match HOST_GROUPS.get(index) {
                Some(group) => group.hosts.contains(&host.as_str()),
                None => !HOST_GROUPS.iter().any(|g| g.hosts.contains(&host.as_str())),
            })
            .count();
        let heading = if hosts.len() < total {
            format!("{title} ({})", (tr.count_of)(hosts.len(), total))
        } else {
            format!("{title} ({})", hosts.len())
        };
        column = column.child(
            Pad::insets(EdgeInsets {
                top: GAP / 4.0,
                ..EdgeInsets::default()
            })
            .child(Named(
                (if open { tr.hide_named } else { tr.show_named })(&heading).into(),
                // The chevron leads, next to the name it opens.
                super::settings::list_row(format!("{}  {heading}", if open { "▾" } else { "▸" }))
                    .width(page_width())
                    .height(30.0)
                    .on_click(move || toggle.toggle_host_group(index)),
            )),
        );
        if !open {
            continue;
        }
        for host in hosts {
            let remove = ws.clone();
            let target = host.clone();
            // The remove buttons stay at the right edge of the field above,
            // filtered or not, and a faint rule under each row ties the
            // name to its button.
            column = column.child(
                Pad::insets(EdgeInsets {
                    left: ROW_PAD + HOST_INDENT,
                    ..EdgeInsets::default()
                })
                .child(
                    Column::new()
                        .width(host_row_width())
                        .child(
                            Row::new()
                                .width(host_row_width())
                                .height(28.0)
                                .align(Align::Center)
                                .justify(Justify::SpaceBetween)
                                .child(Text::new(host.clone()).size(14.0))
                                .child(
                                    remove_icon((tr.remove_named)(host))
                                        .on_click(move || remove.remove_sandbox_host(&target)),
                                ),
                        )
                        .child(Fill::new(host_row_width(), 1.0, rule)),
                ),
            );
        }
    }
    // A removed host can come back, since one click removes it. The undo
    // row sits under the lists, so no row above moves under the pointer.
    if let Some(removed) = removed.filter(|h| !sandbox.allowed_hosts.contains(h)) {
        let undo = ws.clone();
        column = column.child(item(
            scheme,
            (tr.host_removed)(&removed),
            String::new(),
            vec![Box::new(
                button((tr.undo_remove_named)(&removed), tr.undo)
                    .appearance(ButtonAppearance::Outline)
                    .width(BUTTON_WIDTH)
                    .on_click(move || undo.undo_remove_sandbox_host()),
            )],
            BUTTON_WIDTH,
        ));
    }
    let column = column.child(apply_note(ws, scheme));
    page(tr.section_sandbox_hosts, column)
}

/// The buttons in the passthrough warning that seal the sandbox again: a
/// sidecar engine where there is one, or no engine access at all.
/// The text and choices inside the passthrough warning. Once the user kept
/// passthrough, only the warning stays: the dropdown above holds the other
/// choices, and a box of buttons would ask again what was answered.
fn engine_warning(ws: &Workspace, tr: &'static crate::i18n::Strings, acknowledged: bool) -> Column {
    let column = Column::new().width(page_width() - 48.0).gap(8.0).child(
        Text::new(tr.sandbox_engines_note)
            .size(12.5)
            .wrap(WrapMode::Word),
    );
    if acknowledged {
        return column;
    }
    column
        // The way out sits in the warning itself: what each choice costs,
        // then the choices.
        .child(
            Text::new(tr.engines_fixes_note)
                .size(12.5)
                .wrap(WrapMode::Word),
        )
        .child(engine_fixes(ws, tr))
}

fn engine_fixes(ws: &Workspace, tr: &'static crate::i18n::Strings) -> Row {
    let mut row = Row::new().gap(8.0);
    if cfg!(target_os = "linux") {
        let sidecar = ws.clone();
        row = row.child(
            // Filled, as the recommended way out: it keeps containers
            // working and the sandbox whole.
            button(tr.engines_use_sidecar, tr.engines_use_sidecar)
                .appearance(ButtonAppearance::Solid)
                .height(28.0)
                .on_click(move || sidecar.set_sandbox_engines(EngineAccess::Sidecar)),
        );
    }
    let off = ws.clone();
    row = row.child(
        button(tr.engines_turn_off, tr.engines_turn_off)
            .height(28.0)
            .on_click(move || off.set_sandbox_engines(EngineAccess::Off)),
    );
    // Keeping passthrough on purpose ends the status bar's warning and
    // shrinks this box to its warning.
    let keep = ws.clone();
    row.child(
        button(tr.engines_keep, tr.engines_keep)
            .appearance(ButtonAppearance::Outline)
            .height(28.0)
            .on_click(move || keep.acknowledge_sandbox_engines()),
    )
}

/// Width of a host's row on the Hosts page: it ends where the field above
/// it ends.
fn host_row_width() -> f32 {
    page_width() - ROW_PAD - HOST_INDENT
}
/// How far a group's hosts sit in from its heading.
const HOST_INDENT: f32 = 18.0;

/// The Files page under Sandboxing: paths the sandbox may write besides the
/// worktree, and paths it cannot see.
pub fn sandbox_files_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let (sandbox, path, tr) = {
        let inner = ws.borrow();
        (
            inner.settings.sandbox.clone(),
            inner.settings_ui.machines.form.sandbox_path.clone(),
            inner.tr,
        )
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    for (writable, title, list) in [
        (true, tr.sandbox_writable, &sandbox.writable),
        (false, tr.sandbox_hidden, &sandbox.hidden),
    ] {
        column = column.child(section_title(title));
        for entry in list {
            let remove = ws.clone();
            let target = entry.clone();
            column = column.child(item(
                scheme,
                entry.clone(),
                String::new(),
                vec![Box::new(remove_icon((tr.remove_named)(entry)).on_click(
                    move || remove.remove_sandbox_path(writable, &target),
                ))],
                REMOVE_WIDTH,
            ));
        }
    }
    let add_writable = ws.clone();
    let add_hidden = ws.clone();
    column = column
        .child(hinted(
            scheme,
            input(
                ws,
                MachineText::SandboxPath,
                tr.sandbox_path,
                path,
                page_width(),
            ),
        ))
        .child(
            Row::new()
                .gap(GAP)
                .child(
                    button(tr.add_writable, tr.add_writable)
                        .on_click(move || add_writable.add_sandbox_path(true)),
                )
                .child(
                    button(tr.add_hidden, tr.add_hidden)
                        .on_click(move || add_hidden.add_sandbox_path(false)),
                ),
        )
        .child(apply_note(ws, scheme));
    if !cmdterm_env::SandboxKind::native().limits_reads() {
        column = column.child(label(scheme, tr.sandbox_windows_note));
    }
    page(tr.section_sandbox_files, column)
}

/// The Project page: settings of the active project, with the folders its
/// sandboxes may use besides the worktree.
/// The active project's Allowed page, or with `blocked` its Blocked page:
/// the guarded requests its sandboxes send or are refused without a
/// question, each of which can be removed or moved to the other page, and a
/// form that adds one. The Allowed page also has the switch for launches.
pub fn project_answers_section(
    ws: &Workspace,
    scheme: &Scheme,
    blocked: bool,
) -> impl View + use<> {
    let inner = ws.borrow();
    let tr = inner.tr;
    let title = if blocked {
        tr.section_project_blocked
    } else {
        tr.section_project_allowed
    };
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    let Some(project) = inner.state.active().cloned() else {
        drop(inner);
        column = column.child(note(scheme, tr.project_none));
        return page(title, column);
    };
    let guards = crate::runtime::all_guards(inner.ext.sandbox_rules());
    let form = &inner.settings_ui.machines.form;
    let picked = (form.project_guard.clone())
        .or_else(|| guards.first().map(|g| g.id.clone()))
        .unwrap_or_default();
    let host = form.project_answer_host.clone();
    let open = inner.settings_ui.picker == Some(Picker::ProjectGuard);
    let focus = inner.regions.settings_focus;
    drop(inner);

    let id = project.id;
    column = column
        .child(section_title(project.name.clone()))
        .child(note(
            scheme,
            if blocked {
                tr.project_blocked_note
            } else {
                tr.project_allowed_note
            },
        ));
    if project.owned() {
        let text = (tr.project_answers_owner_note)(project.env.label());
        column = column.child(note(scheme, text));
    } else if !project.env.is_local() {
        column = column.child(note(scheme, tr.project_answers_remote_note));
    }
    if !blocked {
        let toggle = ws.clone();
        column = column.child(switch(
            scheme,
            tr.project_launches,
            tr.project_launches_note.to_owned(),
            project.allows_launches,
            move |on| toggle.set_project_launches(id, on),
        ));
    }
    column = column.child(section_title(tr.ext_guards_heading));
    let list = if blocked {
        &project.always_blocked
    } else {
        &project.always_allowed
    };
    if list.is_empty() {
        column = column.child(label(scheme, tr.no_project_folders));
    }
    let move_display = if blocked {
        tr.project_answer_to_allowed
    } else {
        tr.project_answer_to_blocked
    };
    let move_width = super::text_button_width(move_display, 13.0).max(BUTTON_WIDTH);
    for (index, entry) in list.iter().enumerate() {
        let guard = (guards.iter())
            .find(|g| g.id == entry.guard)
            .map_or(entry.guard.as_str(), |g| g.title.as_str());
        let named = (tr.always_entry)(guard, &entry.host);
        let (shift, remove) = (ws.clone(), ws.clone());
        column = column.child(item(
            scheme,
            guard.to_owned(),
            entry.host.clone(),
            vec![
                Box::new(
                    quiet_button(format!("{move_display}: {named}"), move_display)
                        .on_click(move || shift.move_project_answer(id, blocked, index)),
                ),
                Box::new(
                    remove_icon((tr.remove_named)(&named))
                        .on_click(move || remove.remove_project_answer(id, blocked, index)),
                ),
            ],
            move_width + CONTROL_GAP + REMOVE_WIDTH,
        ));
    }

    column = column.child(section_title(tr.project_answer_add_heading));
    let toggle = ws.clone();
    let mut dropdown = Dropdown::new(tr.project_answer_guard)
        .min_width(SELECT_WIDTH)
        .text_size(INPUT_TEXT_SIZE)
        .open(open)
        .on_toggle(move || toggle.toggle_picker(Picker::ProjectGuard));
    for guard in &guards {
        let pick = ws.clone();
        let guard_id = guard.id.clone();
        dropdown = dropdown.option(
            DropdownOption::new(guard.title.clone())
                .selected(guard.id == picked)
                .on_select(move || pick.set_project_answer_guard(&guard_id)),
        );
    }
    column = column.child(focused(scheme, dropdown, open, focus));
    let add = ws.clone();
    let add_width = super::text_button_width(tr.project_answer_add, 13.0).max(BUTTON_WIDTH);
    column = column.child(
        Row::new()
            .gap(GAP)
            .align(Align::Center)
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::ProjectAnswerHost,
                    tr.project_answer_host,
                    host,
                    page_width() - add_width - GAP,
                ),
            ))
            .child(
                button(tr.project_answer_add, tr.project_answer_add)
                    .on_click(move || add.add_project_answer(blocked)),
            ),
    );
    page(title, column)
}

/// What the Project page shows of a project on a scriptschnell-term server.
struct RemotePage {
    address: String,
    secrets: crate::machines::RemoteSecrets,
    name: String,
    value: String,
    var: String,
    hosts: String,
    error: Option<String>,
    /// Server-ready extensions as (name, title, on for this machine).
    extensions: Vec<(String, String, bool)>,
}

/// The Project page's secrets on the project's server and the extensions
/// its sandboxes get there.
fn project_remote_section(
    ws: &Workspace,
    scheme: &Scheme,
    mut column: Column,
    id: u64,
    remote: RemotePage,
) -> Column {
    use crate::machines::RemoteSecrets;
    let tr = ws.tr();
    column = column
        .child(section_title(tr.remote_secrets))
        .child(note(scheme, tr.remote_secrets_note));
    match &remote.secrets {
        RemoteSecrets::Loaded { project, entries } if *project == id => {
            if entries.is_empty() {
                column = column.child(label(scheme, tr.remote_secrets_none));
            }
            for entry in entries {
                let mut subtitle = entry.hosts.join(", ");
                if let Some(var) = &entry.var {
                    subtitle = format!("${var}  {subtitle}");
                }
                let remove = ws.clone();
                let target = entry.name.clone();
                column = column.child(item(
                    scheme,
                    entry.name.clone(),
                    subtitle,
                    vec![Box::new(
                        remove_icon((tr.remove_named)(&entry.name))
                            .on_click(move || remove.remove_remote_secret(id, &target)),
                    )],
                    REMOVE_WIDTH,
                ));
            }
        }
        RemoteSecrets::Failed { project, error } if *project == id => {
            column = column.child(label(scheme, (tr.remote_secrets_failed)(error)));
        }
        _ => column = column.child(label(scheme, tr.remote_secrets_loading)),
    }
    let refresh = ws.clone();
    column = column.child(
        button(tr.remote_secrets_refresh, tr.remote_secrets_refresh)
            .width(BUTTON_WIDTH)
            .on_click(move || refresh.load_remote_secrets(id)),
    );
    let half = ((page_width() - GAP) / 2.0).floor();
    column = column.child(
        Row::new()
            .gap(GAP)
            .align(Align::Center)
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::SecretName,
                    tr.remote_secret_name,
                    remote.name,
                    half,
                ),
            ))
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::SecretVar,
                    tr.remote_secret_var,
                    remote.var,
                    half,
                ),
            )),
    );
    let typed_value = ws.clone();
    let add = ws.clone();
    let value_width = page_width() - BUTTON_WIDTH - GAP;
    column = column
        .child(hinted(
            scheme,
            input(
                ws,
                MachineText::SecretHosts,
                tr.remote_secret_hosts,
                remote.hosts,
                page_width(),
            ),
        ))
        .child(
            Row::new()
                .gap(GAP)
                .align(Align::Center)
                .child(hinted(
                    scheme,
                    Named(
                        tr.secret_value_name.into(),
                        PasswordInput::new(remote.value)
                            .text_size(INPUT_TEXT_SIZE)
                            .hint(tr.remote_secret_value)
                            .height(INPUT_HEIGHT)
                            .width(value_width)
                            .on_input(move |value| {
                                typed_value.set_machine_text(MachineText::SecretValue, value);
                            }),
                    ),
                ))
                .child(
                    button(tr.secret_add_name, tr.remote_secret_add)
                        .width(BUTTON_WIDTH)
                        .on_click(move || add.add_remote_secret(id)),
                ),
        );
    if let Some(error) = remote.error {
        column = column.child(label(scheme, error));
    }
    column = column
        .child(section_title(tr.remote_extensions))
        .child(note(scheme, tr.remote_extensions_note));
    if remote.extensions.is_empty() {
        column = column.child(label(scheme, tr.remote_extensions_none));
    }
    for (name, title, on) in remote.extensions {
        let toggle = ws.clone();
        let address = remote.address.clone();
        let switch = Named(
            title.clone().into(),
            ThemeProvider::new(
                scheme.switch_theme(),
                Switch::new(on).on_toggle(move |on| {
                    toggle.set_remote_sandbox_extension(&address, &name, on);
                }),
            ),
        );
        column = column.child(item(
            scheme,
            title,
            String::new(),
            vec![Box::new(switch)],
            SWITCH_ROOM,
        ));
    }
    column
}

pub fn project_section(ws: &Workspace, scheme: &Scheme) -> impl View + use<> {
    let inner = ws.borrow();
    let tr = inner.tr;
    let mut column = Column::new().width(page_width()).gap(GAP / 2.0);
    let Some(project) = inner.state.active().cloned() else {
        drop(inner);
        column = column
            .child(note(scheme, tr.project_none))
            .child(super::settings::reset_settings(ws, scheme));
        return page(tr.section_project, column);
    };
    let jj = project.uses_jj(inner.settings.jj);
    let runtime = inner
        .active_key()
        .and_then(|(_, path)| project.worktree(&path).map(|w| w.runtime))
        .unwrap_or_default();
    let preparing = inner.active_runtime_preparing();
    let picker = inner.settings_ui.picker;
    let focus = inner.regions.settings_focus;
    let path = inner.settings_ui.machines.form.project_path.clone();
    let env_name = inner.settings_ui.machines.form.project_env_name.clone();
    let env_value = inner.settings_ui.machines.form.project_env_value.clone();
    let env_error = inner.settings_ui.machines.form.project_env_error.clone();
    let path_error = inner.settings_ui.machines.form.project_path_error.clone();
    let network = project.sandbox_settings(&inner.settings.sandbox).network;
    let keyring_available = inner.project_env.available();
    let owned = project.owned();
    let has_locked_env = !owned && inner.project_env.has_locked_vars(&project);
    let subtitle = |storage| match storage {
        crate::project_env::VarStorage::Keyring => tr.project_env_storage_keyring,
        crate::project_env::VarStorage::Loading => tr.project_env_storage_loading,
        crate::project_env::VarStorage::Locked => tr.project_env_storage_locked,
        crate::project_env::VarStorage::Plain if project.temporary => {
            tr.project_env_storage_session
        }
        crate::project_env::VarStorage::Plain => tr.project_env_storage_plain,
    };
    let env_rows: Vec<(String, &str)> = if owned {
        (project.owner_vars.iter())
            .map(|name| (name.clone(), tr.project_env_storage_owner))
            .collect()
    } else {
        (project.env_vars.iter())
            .map(|var| {
                let storage = inner.project_env.var_storage(&project, var);
                (var.name.clone(), subtitle(storage))
            })
            .collect()
    };
    let base = match &inner.settings_ui.machines.form.project_base {
        Some((id, typed)) if *id == project.id => typed.clone(),
        _ => project.base.clone().unwrap_or_default(),
    };
    // Where the desktop's app starts the sandboxes, its own extensions and
    // secrets apply, not the ones of its server's proxy.
    let server = crate::remote_sandbox::server_of(&project.env);
    let remote = server
        .filter(|_| !project.owner_sandboxes())
        .map(|address| {
            let form = &inner.settings_ui.machines.form;
            let enabled = crate::remote_sandbox::enabled(&inner.settings, address);
            RemotePage {
                address: address.to_owned(),
                secrets: inner.settings_ui.machines.secrets.get(),
                name: form.secret_name.clone(),
                value: form.secret_value.clone(),
                var: form.secret_var.clone(),
                hosts: form.secret_hosts.clone(),
                error: form.secret_error.clone(),
                extensions: (inner.ext.extensions())
                    .filter(|ext| ext.server)
                    .map(|ext| {
                        let on = enabled.contains(&ext.name);
                        (ext.name.clone(), ext.display_name().to_owned(), on)
                    })
                    .collect(),
            }
        });
    drop(inner);

    let place = format!("{}  {}", project.env.label(), project.root.display());
    // The project's name heads the page like the other pages' titles.
    column = column
        .child(section_title(project.name.clone()))
        .child(label(scheme, place));
    if project.machine.is_some() {
        column = column.child(note(scheme, (tr.project_machine_note)(project.env.label())));
    }
    if project.owner_sandboxes() {
        column = column.child(note(scheme, tr.project_owner_sandbox_note));
    }
    column = column
        // Room between where the project lives and its first setting.
        .child(Fill::new(1.0, 6.0, schnellui::scene::Color::TRANSPARENT));
    // The switches sit together under the project's name, before the
    // titled sections, so none reads as part of the section above it.
    let id = project.id;
    if !project.is_global() {
        let toggle = ws.clone();
        let id = project.id;
        column = column.child(switch(
            scheme,
            tr.project_jj,
            tr.project_jj_note.to_owned(),
            jj,
            move |on| toggle.set_project_jj(id, on),
        ));
        let (typed, set) = (ws.clone(), ws.clone());
        column = column
            .child(section_title(tr.project_base))
            .child(note(scheme, tr.project_base_note))
            .child(
                Row::new()
                    .gap(GAP)
                    .align(Align::Center)
                    .child(super::Named(
                        // The section title above names the field; the hint
                        // says what empty means.
                        tr.project_base.into(),
                        TextInput::new(base)
                            .text_size(INPUT_TEXT_SIZE)
                            .hint(tr.project_base_hint)
                            .height(INPUT_HEIGHT)
                            .width(page_width() - BUTTON_WIDTH - GAP)
                            .on_input(move |value| typed.set_project_base_draft(id, value)),
                    ))
                    .child(
                        button(tr.base_set_name, tr.project_base_set)
                            .width(BUTTON_WIDTH)
                            .on_click(move || set.apply_project_base_draft(id)),
                    ),
            );

        // Where this project's worktrees run, in place of the Sandboxing
        // page's default.
        column = column
            .child(section_title(tr.setup_runtime))
            .child(note(scheme, tr.project_runtime_note));
        let open = picker == Some(Picker::ProjectRuntime);
        let toggle = ws.clone();
        let pick = ws.clone();
        let mut dropdown = Dropdown::new(tr.setup_runtime)
            .min_width(SELECT_WIDTH)
            .text_size(INPUT_TEXT_SIZE)
            .open(open)
            .on_toggle(move || toggle.toggle_picker(Picker::ProjectRuntime))
            .option(
                DropdownOption::new(tr.runtime_follow_default)
                    .selected(project.runtime.is_none())
                    .on_select(move || pick.pick_project_runtime(id, None)),
            );
        for (choice, title) in runtime_choices(tr) {
            let pick = ws.clone();
            dropdown = dropdown.option(
                DropdownOption::new(title)
                    .selected(project.runtime == Some(choice))
                    .on_select(move || pick.pick_project_runtime(id, Some(choice))),
            );
        }
        column = column.child(focused(scheme, dropdown, open, focus));
        if cfg!(windows) && project.runtime == Some(Runtime::Sandbox) {
            column = column.child(label(scheme, tr.setup_sandbox_note_windows));
        }
        // The shown worktree's devcontainer, the only runtime with anything
        // to rebuild.
        if runtime == Runtime::Devcontainer {
            if preparing {
                column = column.child(label(scheme, tr.runtime_starting));
            }
            let rebuild = ws.clone();
            column = column.child(
                button(tr.rebuild_devcontainer, tr.rebuild_devcontainer)
                    .on_click(move || rebuild.rebuild_devcontainer_from_settings()),
            );
        }
    }
    let env_note = if owned {
        (tr.project_env_owner_note)(project.env.label())
    } else if project.temporary {
        tr.project_env_note_temporary.to_owned()
    } else if keyring_available {
        tr.project_env_note_keyring.to_owned()
    } else {
        tr.project_env_note_plain.to_owned()
    };
    column = column
        .child(section_title(tr.project_env))
        .child(note(scheme, env_note));
    if !project.env.is_local() && !owned {
        column = column.child(note(scheme, tr.project_env_remote_note));
    }
    if has_locked_env && keyring_available {
        let reload = ws.clone();
        column = column.child(
            button(tr.project_env_reload, tr.project_env_reload)
                .on_click(move || reload.reload_project_env_vars(id)),
        );
    }
    if env_rows.is_empty() {
        column = column.child(label(scheme, tr.no_project_folders));
    } else {
        for (name, subtitle) in &env_rows {
            let remove = ws.clone();
            let target = name.clone();
            column = column.child(item(
                scheme,
                name.clone(),
                (*subtitle).to_owned(),
                vec![Box::new(remove_icon((tr.remove_named)(name)).on_click(
                    move || remove.remove_project_env_var(id, &target),
                ))],
                REMOVE_WIDTH,
            ));
        }
    }
    let name_width = ((page_width() - BUTTON_WIDTH - GAP * 2.0) * 0.42).floor();
    let value_width = (page_width() - BUTTON_WIDTH - GAP * 2.0 - name_width).max(80.0);
    let (typed_value, add_env) = (ws.clone(), ws.clone());
    column = column.child(
        Row::new()
            .gap(GAP)
            .align(Align::Center)
            .child(hinted(
                scheme,
                input(
                    ws,
                    MachineText::ProjectEnvName,
                    tr.project_env_name,
                    env_name,
                    name_width,
                ),
            ))
            .child(hinted(
                scheme,
                Named(
                    tr.env_value_name.into(),
                    PasswordInput::new(env_value)
                        .text_size(INPUT_TEXT_SIZE)
                        .hint(tr.project_env_value)
                        .height(INPUT_HEIGHT)
                        .width(value_width)
                        .on_input(move |value| {
                            typed_value.set_machine_text(MachineText::ProjectEnvValue, value);
                        }),
                ),
            ))
            .child(
                button(tr.project_env_add, tr.project_env_add)
                    .width(BUTTON_WIDTH)
                    .on_click(move || add_env.add_project_env_var()),
            ),
    );
    if let Some(error) = env_error {
        column = column.child(label(scheme, error));
    }

    column = compute_section(
        ws,
        scheme,
        column,
        Some(id),
        &project.compute,
        compute_form(ws),
    );

    if let Some(remote) = remote {
        column = project_remote_section(ws, scheme, column, id, remote);
    }

    column = column
        .child(section_title(tr.project_folders))
        .child(note(scheme, tr.project_folders_note));
    if runtime != Runtime::Sandbox {
        let sandbox = ws.clone();
        column = column.child(note(scheme, tr.project_not_sandboxed)).child(
            button(tr.run_in_sandbox, tr.run_in_sandbox)
                .on_click(move || sandbox.pick_project_runtime(id, Some(Runtime::Sandbox))),
        );
    }
    let server = crate::remote_sandbox::server_of(&project.env).is_some();
    if server {
        column = column.child(note(scheme, tr.project_server_note));
    } else if !project.env.is_local() {
        column = column.child(note(scheme, tr.project_remote_note));
    }
    for (writable, title, list) in [
        (true, tr.project_writable, &project.sandbox.writable),
        (false, tr.project_readable, &project.sandbox.readable),
    ] {
        // The list's name in ink, so it reads as a heading over its
        // entries; an empty list says so on the same line.
        let mut heading = Row::new()
            .gap(8.0)
            .align(Align::Center)
            .child(Text::new(title).size(13.0).bold());
        if list.is_empty() {
            heading = heading.child(label(scheme, tr.no_project_folders));
        }
        column = column.child(
            Pad::insets(EdgeInsets {
                top: 4.0,
                ..EdgeInsets::default()
            })
            .child(heading),
        );
        for entry in list {
            let remove = ws.clone();
            let target = entry.clone();
            // Says why a folder typed before, or in `state.json`, does not
            // apply where the project is.
            let unused = match crate::machines::folder_use(&project.env, entry, network) {
                FolderUse::Applies => "",
                FolderUse::NotAbsolute => tr.project_folder_unused_relative,
                FolderUse::AbsoluteOnly => tr.project_folder_unused_home,
                FolderUse::NeedsNetwork => tr.project_folder_unused_network,
            };
            column = column.child(item(
                scheme,
                entry.clone(),
                unused.to_owned(),
                vec![Box::new(remove_icon((tr.remove_named)(entry)).on_click(
                    move || remove.remove_project_sandbox_path(writable, &target),
                ))],
                REMOVE_WIDTH,
            ));
        }
    }
    let add_writable = ws.clone();
    let add_readable = ws.clone();
    // The chooser shows this machine's folders, so remote projects type theirs.
    let path_input = if project.env.is_local() {
        let choose = ws.clone();
        let title = tr.choose_a_folder;
        Box::new(
            Row::new()
                .gap(GAP)
                .align(Align::Center)
                .child(hinted(
                    scheme,
                    input(
                        ws,
                        MachineText::ProjectPath,
                        tr.sandbox_path,
                        path,
                        page_width() - BUTTON_WIDTH - GAP,
                    ),
                ))
                .child(
                    button(tr.choose_folder, tr.open_folder)
                        .width(BUTTON_WIDTH)
                        .tooltip(tr.choose_a_folder)
                        .on_click(move || {
                            choose.choose_folder(title, FolderTarget::ProjectSandbox);
                        }),
                ),
        ) as Box<dyn View>
    } else {
        let hint = if server {
            tr.project_server_path
        } else {
            tr.project_remote_path
        };
        Box::new(hinted(
            scheme,
            input(ws, MachineText::ProjectPath, hint, path, page_width()),
        ))
    };
    column = column.child(path_input);
    if let Some(error) = path_error {
        column = column.child(label(scheme, error));
    }
    column = column.child(
        Row::new()
            .gap(GAP)
            .child(
                button(tr.add_writable, tr.add_writable)
                    .on_click(move || add_writable.add_project_sandbox_path(true)),
            )
            .child(
                button(tr.add_readable, tr.add_readable)
                    .on_click(move || add_readable.add_project_sandbox_path(false)),
            ),
    );
    // Windows open on this machine's display, which a project on another
    // machine cannot reach.
    if project.env.is_local() {
        column = column
            .child(section_title(tr.sandbox_gui))
            .child(note(scheme, tr.project_gui_note));
        let open = picker == Some(Picker::ProjectGui);
        let toggle = ws.clone();
        let mut dropdown = Dropdown::new(tr.sandbox_gui)
            .min_width(SELECT_WIDTH)
            .text_size(INPUT_TEXT_SIZE)
            .open(open)
            .on_toggle(move || toggle.toggle_picker(Picker::ProjectGui));
        for (choice, title) in [
            (None, tr.runtime_follow_default),
            (Some(true), tr.gui_allowed),
            (Some(false), tr.gui_not_allowed),
        ] {
            let pick = ws.clone();
            dropdown = dropdown.option(
                DropdownOption::new(title)
                    .selected(project.sandbox.gui == choice)
                    .on_select(move || pick.pick_project_gui(id, choice)),
            );
        }
        column = column.child(focused(scheme, dropdown, open, focus));
    }
    // The sound server is this machine's too, and only bubblewrap keeps
    // sandboxes from it.
    if project.env.is_local() && cfg!(target_os = "linux") {
        column = column
            .child(section_title(tr.sandbox_sound))
            .child(note(scheme, tr.project_sound_note));
        let open = picker == Some(Picker::ProjectSound);
        let toggle = ws.clone();
        let mut dropdown = Dropdown::new(tr.sandbox_sound)
            .min_width(SELECT_WIDTH)
            .text_size(INPUT_TEXT_SIZE)
            .open(open)
            .on_toggle(move || toggle.toggle_picker(Picker::ProjectSound));
        for (choice, title) in [
            (None, tr.runtime_follow_default),
            (Some(true), tr.gui_allowed),
            (Some(false), tr.gui_not_allowed),
        ] {
            let pick = ws.clone();
            dropdown = dropdown.option(
                DropdownOption::new(title)
                    .selected(project.sandbox.sound == choice)
                    .on_select(move || pick.pick_project_sound(id, choice)),
            );
        }
        column = column.child(focused(scheme, dropdown, open, focus));
    }
    column = column
        .child(section_title(tr.sandbox_nested))
        .child(note(scheme, tr.project_nested_note));
    let open = picker == Some(Picker::ProjectNested);
    let toggle = ws.clone();
    let mut dropdown = Dropdown::new(tr.sandbox_nested)
        .min_width(SELECT_WIDTH)
        .text_size(INPUT_TEXT_SIZE)
        .open(open)
        .on_toggle(move || toggle.toggle_picker(Picker::ProjectNested));
    for (choice, title) in [(true, tr.gui_allowed), (false, tr.gui_not_allowed)] {
        let pick = ws.clone();
        dropdown = dropdown.option(
            DropdownOption::new(title)
                .selected(project.sandbox.nested == choice)
                .on_select(move || pick.pick_project_nested(id, choice)),
        );
    }
    column = column.child(focused(scheme, dropdown, open, focus));
    column = column.child(super::settings::reset_settings(ws, scheme));
    page(tr.section_project, column)
}
