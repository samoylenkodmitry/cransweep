//! The window: a summary of the disk, a chip per category and a card per
//! rule. A card lists its items with a tick box each, shows its size over
//! the last scans and deletes the ticked items after a confirmation.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use cranpose::prelude::*;
use cranpose_core::{LaunchedEffect, remember};
use cranpose_coroflow::{Handle, StateFlowCollect, rememberHandle};
use cranpose_liquid::prelude::*;
use cranpose_ui::widgets::{FlowRow, FlowSpec, Icon};

use crate::age;
use crate::files;
use crate::fsutil::{ago, bytes, tilde};
use crate::history::Sample;
use crate::icons;
use crate::model::{Action, Category, Item, Line};
use crate::patch;
use crate::programs;
use crate::rules::{self, Keeps, Rule};
use crate::store::{AppState, Done, Running, Step, Store};
use crate::system;

const ACCENT: Color = Color::from_rgb_u8(255, 107, 53);

#[composable]
pub fn App() {
    LiquidTheme(
        LiquidThemeSpec::system_with_accent(SchemeMode::Auto, ACCENT),
        Screen,
    );
}

fn tint(category: Category) -> Color {
    match category {
        Category::Builds => Color::from_rgb_u8(255, 159, 10),
        Category::Checkouts => Color::from_rgb_u8(255, 204, 0),
        Category::Caches => Color::from_rgb_u8(10, 132, 255),
        Category::Agents => Color::from_rgb_u8(191, 90, 242),
        Category::Ci => Color::from_rgb_u8(64, 200, 224),
        Category::Xcode => Color::from_rgb_u8(94, 92, 230),
        Category::Android => Color::from_rgb_u8(61, 220, 132),
        Category::Toolchains => Color::from_rgb_u8(255, 69, 58),
        Category::Browsers => Color::from_rgb_u8(255, 55, 95),
        Category::Programs => Color::from_rgb_u8(0, 199, 190),
        Category::Files => Color::from_rgb_u8(172, 142, 104),
    }
}

fn items_text(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

fn programs_text(count: usize) -> String {
    if count == 1 {
        "1 program".to_owned()
    } else {
        format!("{count} programs")
    }
}

fn colored(style: &TextStyle, color: Color) -> TextStyle {
    let mut style = style.clone();
    style.span_style.color = Some(color);
    style
}

#[composable]
fn Screen() {
    let store = rememberHandle(|| Arc::new(Store::new()));
    LaunchedEffect((), move |_| async move {
        store.get().scan();
    });
    let state = Rc::new(store.get().state().collectAsStateWithLifecycle().get());
    let filter = rememberMutableStateOf(|| None::<Category>);
    let open = rememberMutableStateOf(BTreeSet::<&'static str>::new);
    let confirm = rememberMutableStateOf(|| None::<&'static str>);
    let scroll = remember(|| ScrollState::new(0.0)).with(|scroll| *scroll);
    let colors = liquid_colors();
    let dialog_state = Rc::clone(&state);
    Box(
        Modifier::empty()
            .fill_max_size()
            .background(colors.background),
        BoxSpec::default(),
        move || {
            let state = Rc::clone(&state);
            Column(
                Modifier::empty().fill_max_size(),
                ColumnSpec::default(),
                move || {
                    let status = Rc::clone(&state);
                    let state = Rc::clone(&state);
                    Column(
                        Modifier::empty()
                            .fill_max_width()
                            .weight(1.0)
                            .vertical_scroll(scroll, false)
                            .padding_symmetric(28.0, 24.0),
                        ColumnSpec::default()
                            .vertical_arrangement(LinearArrangement::SpacedBy(18.0)),
                        move || {
                            Header(store, Rc::clone(&state));
                            Stats(Rc::clone(&state));
                            if let Some(line) = programs::swap_line(state.swap) {
                                SwapLine(line);
                            }
                            AgePanel(store, state.age());
                            Filters(filter, Rc::clone(&state));
                            for rule in rules::active() {
                                if filter.get().is_some_and(|only| only != rule.category) {
                                    continue;
                                }
                                let found = state.found.get(rule.id);
                                let empty = found.is_some_and(|found| {
                                    found.done && found.items.is_empty() && found.told.is_empty()
                                });
                                let shown = state.done.contains_key(rule.id)
                                    || state.nuking() == Some(rule.id);
                                if empty && !shown && filter.get().is_none() {
                                    continue;
                                }
                                RuleCard(store, rule, Rc::clone(&state), open, confirm);
                            }
                            Text(
                                "Cransweep deletes only what a card lists and only after you confirm. \
                             Items in use stay. You can tick a build folder in use to force its delete. \
                             It stops only the programs that you tick.",
                                Modifier::empty().padding_symmetric(4.0, 8.0),
                                colored(
                                    &liquid_typography().caption1,
                                    liquid_colors().tertiary_label,
                                ),
                            );
                        },
                    );
                    // The status comes and goes below the cards, so they stay
                    // where they are.
                    let busy = status.running.is_some()
                        || !status.waiting.is_empty()
                        || status.scan_waits
                        || status.message.is_some();
                    if busy {
                        Box(
                            Modifier::empty()
                                .fill_max_width()
                                .padding_each(28.0, 8.0, 28.0, 16.0),
                            BoxSpec::default(),
                            {
                                let status = Rc::clone(&status);
                                move || StatusBar(store, Rc::clone(&status))
                            },
                        );
                    }
                },
            );
            ConfirmNuke(store, Rc::clone(&dialog_state), confirm);
        },
    );
}

fn title_of(rule_id: &str) -> &'static str {
    rules::rule(rule_id).map_or("a rule", |rule| rule.title)
}

// The line that says what a running delete does now, and the share of its
// bytes that is gone.
fn running_text(running: &Running) -> (String, String, f32) {
    let title = title_of(running.rule);
    let progress = &running.progress;
    if rules::rule(running.rule).is_some_and(Rule::programs) {
        return stopping_text(title, running);
    }
    let share = if progress.total > 0 {
        (progress.passed as f32 / progress.total as f32).min(1.0)
    } else {
        0.0
    };
    match running.step {
        Step::Checking => (
            format!("Checking {title}"),
            format!(
                "The rule scans again, so that {} in use now stay.",
                if progress.items == 1 {
                    "an item"
                } else {
                    "items"
                }
            ),
            0.0,
        ),
        Step::Deleting => (
            format!(
                "Deleting {title}: item {} of {}",
                progress.item.max(1),
                progress.items
            ),
            format!(
                "{}. {} freed, {} files and folders removed.",
                progress.label,
                bytes(progress.freed),
                progress.entries
            ),
            share,
        ),
        Step::Measuring => (
            format!("Measuring what is left in {title}"),
            format!("{} freed.", bytes(progress.freed)),
            1.0,
        ),
    }
}

// The same for the stop of programs, which frees no disk space.
fn stopping_text(title: &str, running: &Running) -> (String, String, f32) {
    let progress = &running.progress;
    let passed = progress.item.saturating_sub(1) as f32 / progress.items.max(1) as f32;
    match running.step {
        Step::Checking => (
            format!("Checking {title}"),
            "A program that ended needs no stop.".to_owned(),
            0.0,
        ),
        Step::Deleting => (
            format!(
                "Stopping {title}: {} of {}",
                progress.item.max(1),
                progress.items
            ),
            format!("{} can need some seconds to quit.", progress.label),
            passed,
        ),
        Step::Measuring => (
            format!("Checking what still runs in {title}"),
            String::new(),
            1.0,
        ),
    }
}

#[composable]
fn StatusBar(store: Handle<Arc<Store>>, state: Rc<AppState>) {
    let colors = liquid_colors();
    Card(Modifier::empty().fill_max_width(), move || {
        let state = Rc::clone(&state);
        Column(
            Modifier::empty().fill_max_width().padding(14.0),
            ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(10.0)),
            move || {
                if let Some(running) = state.running.clone() {
                    let (title, detail, share) = running_text(&running);
                    Row(
                        Modifier::empty().fill_max_width(),
                        RowSpec::default()
                            .vertical_alignment(VerticalAlignment::CenterVertically)
                            .horizontal_arrangement(LinearArrangement::SpacedBy(12.0)),
                        move || {
                            LiquidActivityIndicator(
                                Modifier::empty(),
                                LiquidActivityIndicatorSize::Medium,
                                None,
                            );
                            let (title, detail) = (title.clone(), detail.clone());
                            Column(
                                Modifier::empty().weight(1.0),
                                ColumnSpec::default()
                                    .vertical_arrangement(LinearArrangement::SpacedBy(4.0)),
                                move || {
                                    Text(
                                        title.clone(),
                                        Modifier::empty(),
                                        colored(&liquid_typography().headline, colors.label),
                                    );
                                    Text(
                                        detail.clone(),
                                        Modifier::empty(),
                                        colored(
                                            &liquid_typography().footnote,
                                            colors.secondary_label,
                                        ),
                                    );
                                    LiquidLinearProgressIndicator(
                                        Modifier::empty().fill_max_width(),
                                        share,
                                    );
                                },
                            );
                        },
                    );
                }
                let mut next: Vec<String> = state
                    .waiting
                    .iter()
                    .map(|rule| title_of(rule).to_owned())
                    .collect();
                if state.scan_waits {
                    next.push("a scan".to_owned());
                }
                if !next.is_empty() {
                    Text(
                        format!("Waiting: {}.", next.join(", ")),
                        Modifier::empty(),
                        colored(&liquid_typography().subheadline, colors.secondary_label),
                    );
                }
                if let Some(message) = state.message.clone() {
                    Row(
                        Modifier::empty().fill_max_width(),
                        RowSpec::default()
                            .vertical_alignment(VerticalAlignment::CenterVertically)
                            .horizontal_arrangement(LinearArrangement::SpacedBy(12.0)),
                        move || {
                            if message.ok {
                                Icon(icons::CHECK_CIRCLE, None, 22.0, colors.success);
                            } else {
                                Icon(icons::WARNING, None, 22.0, colors.warning);
                            }
                            Text(
                                message.text.clone(),
                                Modifier::empty().weight(1.0),
                                colored(&liquid_typography().callout, colors.label),
                            );
                            GlassIconButton(
                                Modifier::empty(),
                                GlassButtonSpec::plain(),
                                32.0,
                                move || store.get().dismiss_message(),
                                icons_close(),
                            );
                        },
                    );
                }
            },
        );
    });
}

#[composable]
fn Header(store: Handle<Arc<Store>>, state: Rc<AppState>) {
    let colors = liquid_colors();
    let scanning = state.scanning;
    let walking = !state.walking.is_empty();
    let at_home = state.walking.contains(files::AT_HOME);
    let scanned_at = state.scanned_at;
    Row(
        Modifier::empty().fill_max_width(),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(16.0)),
        move || {
            Box(
                Modifier::empty()
                    .size_points(56.0, 56.0)
                    .rounded_corners(16.0)
                    .background(ACCENT),
                BoxSpec::default().content_alignment(Alignment::CENTER),
                || {
                    Icon(icons::BROOM, None, 32.0, Color::WHITE);
                },
            );
            Column(
                Modifier::empty().weight(1.0),
                ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(2.0)),
                move || {
                    Text(
                        "Cransweep",
                        Modifier::empty(),
                        colored(&liquid_typography().title1, colors.label),
                    );
                    let line = match (scanning, scanned_at) {
                        (true, _) => "Scanning the disk…".to_owned(),
                        (false, Some(_)) if at_home => "Looking for big files…".to_owned(),
                        (false, Some(_)) if walking => "Looking at attached disks…".to_owned(),
                        (false, Some(at)) => {
                            format!("Last scan {}", ago(SystemTime::now(), at))
                        }
                        (false, None) => "Not scanned yet".to_owned(),
                    };
                    Text(
                        format!(
                            "The trash that comes back on this {}. {line}.",
                            system::COMPUTER
                        ),
                        Modifier::empty(),
                        colored(&liquid_typography().subheadline, colors.secondary_label),
                    );
                },
            );
            if scanning || walking {
                LiquidActivityIndicator(
                    Modifier::empty(),
                    LiquidActivityIndicatorSize::Medium,
                    None,
                );
            }
            GlassButton(
                Modifier::empty(),
                GlassButtonSpec::prominent(),
                move || store.get().scan(),
                move || {
                    Row(
                        Modifier::empty(),
                        RowSpec::default()
                            .vertical_alignment(VerticalAlignment::CenterVertically)
                            .horizontal_arrangement(LinearArrangement::SpacedBy(8.0)),
                        || {
                            Icon(icons::REFRESH, None, 18.0, Color::WHITE);
                            GlassButtonLabel("Scan".into(), GlassButtonSpec::prominent());
                        },
                    );
                },
            );
        },
    );
}

fn icons_close() -> &'static str {
    cranpose_liquid::icons::CLOSE
}

#[composable]
fn Stats(state: Rc<AppState>) {
    let reclaimable = state.reclaimable();
    let disk = state.disk;
    let freed = state.history.freed_total;
    Row(
        Modifier::empty().fill_max_width(),
        RowSpec::default().horizontal_arrangement(LinearArrangement::SpacedBy(14.0)),
        move || {
            StatTile(
                icons::FLAME,
                ACCENT,
                bytes(reclaimable),
                "ready to delete".to_owned(),
                None,
            );
            let used = if disk.total == 0 {
                0.0
            } else {
                1.0 - disk.free as f32 / disk.total as f32
            };
            StatTile(
                icons::DISK,
                Color::from_rgb_u8(10, 132, 255),
                bytes(disk.free),
                format!("free of {}", bytes(disk.total)),
                Some(used),
            );
            StatTile(
                icons::HISTORY,
                Color::from_rgb_u8(48, 209, 88),
                bytes(freed),
                "deleted with Cransweep".to_owned(),
                None,
            );
        },
    );
}

// What takes space of the disk and has no card, as no delete helps.
#[composable]
fn SwapLine(line: String) {
    let colors = liquid_colors();
    Row(
        Modifier::empty()
            .fill_max_width()
            .padding_symmetric(4.0, 0.0),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(10.0)),
        move || {
            Icon(icons::CHIP, None, 18.0, colors.warning);
            Text(
                line.clone(),
                Modifier::empty().weight(1.0),
                colored(&liquid_typography().footnote, colors.secondary_label),
            );
        },
    );
}

// The slider that says how long something must be untouched to count as old.
#[composable]
fn AgePanel(store: Handle<Arc<Store>>, age: Option<Duration>) {
    let colors = liquid_colors();
    // The thumb follows the pointer between the stops.
    let place = rememberMutableStateOf(move || age::position(age.unwrap_or(START)));
    Card(Modifier::empty().fill_max_width(), move || {
        Column(
            Modifier::empty().fill_max_width().padding(18.0),
            ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(10.0)),
            move || {
                let (title, text) = match age {
                    Some(age) => (
                        format!("Old means untouched for {}", age::words(age)),
                        "This limit holds for checkouts, agent folders, temporary files and big \
                         files. Builds and caches keep their own limits.",
                    ),
                    None => (
                        "Each card has its own age limit".to_owned(),
                        "Move the slider to set how long checkouts, agent folders, temporary \
                         files and big files must be untouched to count as old.",
                    ),
                };
                Row(
                    Modifier::empty().fill_max_width(),
                    RowSpec::default()
                        .vertical_alignment(VerticalAlignment::CenterVertically)
                        .horizontal_arrangement(LinearArrangement::SpacedBy(14.0)),
                    move || {
                        Badge(icons::HISTORY, ACCENT, 44.0);
                        let title = title.clone();
                        Column(
                            Modifier::empty().weight(1.0),
                            ColumnSpec::default()
                                .vertical_arrangement(LinearArrangement::SpacedBy(3.0)),
                            move || {
                                Text(
                                    title.clone(),
                                    Modifier::empty(),
                                    colored(&liquid_typography().headline, colors.label),
                                );
                                Text(
                                    text,
                                    Modifier::empty(),
                                    colored(&liquid_typography().footnote, colors.secondary_label),
                                );
                            },
                        );
                        if age.is_some() {
                            TextAction("Use own limits", move || {
                                place.set(age::position(START));
                                store.get().set_age(None);
                            });
                        }
                    },
                );
                LiquidSlider(
                    Modifier::empty().fill_max_width(),
                    place.get(),
                    move |position| {
                        place.set(position);
                        store.get().set_age(Some(age::at(position)));
                    },
                );
                AgeMarks();
            },
        );
    });
}

// The place of the slider while each card has its own limit: that of the
// checkouts.
const START: Duration = Duration::from_secs(8 * 3_600);
// The width of the thumb of the slider. Its center is at a mark.
const THUMB: f32 = 37.0;
// The room for a time under the slider with text of the usual size.
const MARK: (f32, f32) = (64.0, 16.0);

// The left end of a mark of the width `mark` in a line of the width `width`. The
// line of a narrow window can be shorter than the mark.
fn mark_start(center: f32, mark: f32, width: f32) -> f32 {
    (center - mark / 2.0).min(width - mark).max(0.0)
}

// The times under the slider, each at its place on the logarithmic scale.
#[composable]
fn AgeMarks() {
    // The person can set a larger text in the system.
    let scale = local_density().current().font_scale().max(1.0);
    let (mark, line) = (MARK.0 * scale, MARK.1 * scale);
    BoxWithConstraints(Modifier::empty().fill_max_width(), move |scope| {
        let width = scope.constraints().max_width;
        Box(
            Modifier::empty().fill_max_width().height(line),
            BoxSpec::default(),
            move || {
                for (age, text) in age::MARKS {
                    let place = age::position(age);
                    let center = THUMB / 2.0 + (width - THUMB) * place;
                    let alignment = match place {
                        0.0 => Alignment::CENTER_START,
                        1.0 => Alignment::CENTER_END,
                        _ => Alignment::CENTER,
                    };
                    Box(
                        Modifier::empty()
                            .size_points(mark, line)
                            .offset(mark_start(center, mark, width), 0.0),
                        BoxSpec::default().content_alignment(alignment),
                        move || {
                            Text(
                                text,
                                Modifier::empty(),
                                colored(
                                    &liquid_typography().caption1,
                                    liquid_colors().tertiary_label,
                                ),
                            );
                        },
                    );
                }
            },
        );
    });
}

#[composable]
fn StatTile(icon: &'static str, color: Color, value: String, caption: String, fill: Option<f32>) {
    let colors = liquid_colors();
    Card(Modifier::empty().weight(1.0), move || {
        let value = value.clone();
        let caption = caption.clone();
        Column(
            Modifier::empty().fill_max_width().padding(16.0),
            ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(6.0)),
            move || {
                let value = value.clone();
                Row(
                    Modifier::empty(),
                    RowSpec::default()
                        .vertical_alignment(VerticalAlignment::CenterVertically)
                        .horizontal_arrangement(LinearArrangement::SpacedBy(8.0)),
                    move || {
                        Badge(icon, color, 28.0);
                        Text(
                            value.clone(),
                            Modifier::empty(),
                            colored(&liquid_typography().title2, colors.label),
                        );
                    },
                );
                Text(
                    caption.clone(),
                    Modifier::empty(),
                    colored(&liquid_typography().footnote, colors.secondary_label),
                );
                if let Some(fill) = fill {
                    LiquidLinearProgressIndicator(Modifier::empty().fill_max_width(), fill);
                }
            },
        );
    });
}

// An icon on a rounded square of its own color.
#[composable]
fn Badge(icon: &'static str, color: Color, side: f32) {
    Box(
        Modifier::empty()
            .size_points(side, side)
            .rounded_corners(side * 0.28)
            .background(color.with_alpha(0.18)),
        BoxSpec::default().content_alignment(Alignment::CENTER),
        move || {
            Icon(icon, None, side * 0.6, color);
        },
    );
}

#[composable]
fn Filters(filter: MutableState<Option<Category>>, state: Rc<AppState>) {
    FlowRow(
        Modifier::empty().fill_max_width(),
        FlowSpec::new()
            .main_axis_spacing(8.0)
            .cross_axis_spacing(8.0),
        move || {
            LiquidChip(
                Modifier::empty(),
                filter.get().is_none(),
                move || filter.set(None),
                "All".into(),
            );
            for category in Category::ALL {
                // Such as Xcode on Linux.
                if !rules::active().iter().any(|rule| rule.category == category) {
                    continue;
                }
                let size: u64 = rules::active()
                    .iter()
                    .filter(|rule| rule.category == category)
                    .map(|rule| state.rule_bytes(rule.id))
                    .sum();
                let label = if size > 0 {
                    format!("{}  {}", category.title(), bytes(size))
                } else {
                    category.title().to_owned()
                };
                LiquidChip(
                    Modifier::empty(),
                    filter.get() == Some(category),
                    move || filter.set(Some(category)),
                    label.into(),
                );
            }
        },
    );
}

#[composable]
fn RuleCard(
    store: Handle<Arc<Store>>,
    rule: &'static Rule,
    state: Rc<AppState>,
    open: MutableState<BTreeSet<&'static str>>,
    confirm: MutableState<Option<&'static str>>,
) {
    let color = tint(rule.category);
    let found = state.found.get(rule.id).cloned().unwrap_or_default();
    let total: u64 = found.items.iter().map(|item| item.bytes).sum();
    let summary = Summary {
        programs: rule.programs(),
        memory: found.items.iter().map(|item| item.memory).sum(),
        total,
        count: found.items.len(),
        held: found
            .items
            .iter()
            .filter(|item| item.held().is_some() && !state.ticked(item))
            .count(),
        busy: found
            .items
            .iter()
            .filter(|item| item.busy.is_some())
            .count(),
        done: found.done,
        nuking: state.nuking() == Some(rule.id),
        waiting: state.waits(rule.id),
        chosen: state.chosen(rule.id).len(),
        chosen_bytes: state.chosen_bytes(rule.id),
    };
    let expanded = open.get().contains(rule.id);
    let history = state.history.rule(rule.id).cloned().unwrap_or_default();
    let scans: Vec<u64> = history.scans.iter().map(|sample| sample.bytes).collect();
    let last_nuke = history
        .nukes
        .last()
        .copied()
        .zip(history.left.last().copied());
    let told: Vec<Line> = found.told.into_iter().chain(found.more).collect();
    let age = state.age();
    let items = Rc::new(found.items);
    let ticked: Rc<Vec<bool>> = Rc::new(items.iter().map(|item| state.ticked(item)).collect());
    let running = state
        .running
        .clone()
        .filter(|running| running.rule == rule.id);
    let done = state.done.get(rule.id).cloned();
    Card(Modifier::empty().fill_max_width(), move || {
        let items = Rc::clone(&items);
        let ticked = Rc::clone(&ticked);
        let scans = scans.clone();
        let running = running.clone();
        let done = done.clone();
        let told = told.clone();
        Column(
            Modifier::empty().fill_max_width().padding(18.0),
            ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(12.0)),
            move || {
                RuleHeader(rule, color, scans.clone(), summary, age, confirm);
                Told(told.clone());
                if let Some(running) = running.clone() {
                    CardProgress(running);
                } else if summary.waiting {
                    Text(
                        "This delete waits for the scan or delete that runs now.",
                        Modifier::empty(),
                        colored(
                            &liquid_typography().footnote,
                            liquid_colors().secondary_label,
                        ),
                    );
                }
                if let Some(done) = done.clone() {
                    DoneLines(done, rule.programs());
                }
                if let Some((last, left)) = last_nuke.filter(|_| !rule.programs()) {
                    // Under another limit the list has other items, so its
                    // size tells no growth.
                    let same = age.is_none() || !matches!(rule.keeps, Keeps::Young(_));
                    CameBack(last, left, same.then_some(summary.total));
                }
                if !items.is_empty() {
                    Disclosure(store, rule, open, expanded, items.len());
                }
                if expanded {
                    ItemList(store, Rc::clone(&items), Rc::clone(&ticked), color);
                }
            },
        );
    });
}

// The numbers a rule card shows in its header.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Summary {
    /// The items are programs, whose size is `memory` and not `total`.
    programs: bool,
    memory: u64,
    total: u64,
    count: usize,
    /// The items that stay, and those among them that no tick can force.
    held: usize,
    busy: usize,
    done: bool,
    nuking: bool,
    waiting: bool,
    chosen: usize,
    chosen_bytes: u64,
}

#[composable]
fn RuleHeader(
    rule: &'static Rule,
    color: Color,
    scans: Vec<u64>,
    summary: Summary,
    age: Option<Duration>,
    confirm: MutableState<Option<&'static str>>,
) {
    Row(
        Modifier::empty().fill_max_width(),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(14.0)),
        move || {
            Badge(rule.icon, color, 44.0);
            RuleTitle(rule, age);
            if !rule.programs() {
                Sparkline(scans.clone(), color);
            }
            RuleSize(summary);
            if summary.nuking {
                LiquidActivityIndicator(
                    Modifier::empty(),
                    LiquidActivityIndicatorSize::Medium,
                    Some(color),
                );
            } else if summary.waiting {
                GlassButton(
                    Modifier::empty(),
                    GlassButtonSpec::plain(),
                    || {},
                    || GlassButtonLabel("Waiting".into(), GlassButtonSpec::plain()),
                );
            } else {
                let all_busy = summary.count > 0 && summary.busy == summary.count;
                let action = if summary.programs {
                    format!("Stop {}", programs_text(summary.chosen))
                } else {
                    format!("Nuke {}", bytes(summary.chosen_bytes))
                };
                NukeButton(
                    action,
                    summary.chosen > 0,
                    summary.count,
                    all_busy,
                    move || confirm.set(Some(rule.id)),
                );
            }
        },
    );
}

// What the rule says about the disks and folders that it read.
#[composable]
fn Told(told: Vec<Line>) {
    for line in &told {
        Text(
            line.text.clone(),
            Modifier::empty(),
            colored(
                &liquid_typography().footnote,
                liquid_colors().secondary_label,
            ),
        );
    }
}

// The step of the delete of this card and its bar.
#[composable]
fn CardProgress(running: Running) {
    let (title, detail, share) = running_text(&running);
    Column(
        Modifier::empty().fill_max_width(),
        ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(4.0)),
        move || {
            let colors = liquid_colors();
            Text(
                format!("{title}. {detail}"),
                Modifier::empty(),
                colored(&liquid_typography().footnote, colors.secondary_label),
            );
            LiquidLinearProgressIndicator(Modifier::empty().fill_max_width(), share);
        },
    );
}

// The most lines of one kind that a card shows for the last delete.
const SHOWN_LINES: usize = 3;

// What the last delete of this card did: the counts, then what stayed and
// what failed.
#[composable]
fn DoneLines(done: Done, programs: bool) {
    Column(
        Modifier::empty().fill_max_width(),
        ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(4.0)),
        move || {
            let colors = liquid_colors();
            let ok = done.ok();
            Row(
                Modifier::empty().fill_max_width(),
                RowSpec::default()
                    .vertical_alignment(VerticalAlignment::CenterVertically)
                    .horizontal_arrangement(LinearArrangement::SpacedBy(8.0)),
                {
                    let done = done.clone();
                    move || {
                        if ok {
                            Icon(icons::CHECK_CIRCLE, None, 16.0, colors.success);
                        } else {
                            Icon(icons::WARNING, None, 16.0, colors.warning);
                        }
                        let text = if programs {
                            format!(
                                "The last stop ended {} of {}.{}",
                                done.deleted,
                                programs_text(done.asked),
                                done.gone_already()
                            )
                        } else {
                            format!(
                                "The last delete removed {} of {} items and freed {}.{}",
                                done.deleted,
                                done.asked,
                                bytes(done.freed),
                                done.gone_already()
                            )
                        };
                        Text(
                            text,
                            Modifier::empty().weight(1.0),
                            colored(&liquid_typography().footnote, colors.label),
                        );
                    }
                },
            );
            let saved: Vec<String> = done.saved.iter().map(|path| tilde(path)).collect();
            for (heading, lines) in [
                ("Stayed", &done.stayed),
                ("Failed", &done.errors),
                ("Saved", &saved),
            ] {
                for line in lines.iter().take(SHOWN_LINES) {
                    Text(
                        format!("{heading}: {line}"),
                        Modifier::empty().padding_each(24.0, 0.0, 0.0, 0.0),
                        colored(&liquid_typography().caption1, colors.secondary_label),
                    );
                }
                if lines.len() > SHOWN_LINES {
                    Text(
                        format!(
                            "{heading}: {} more, listed in the log.",
                            lines.len() - SHOWN_LINES
                        ),
                        Modifier::empty().padding_each(24.0, 0.0, 0.0, 0.0),
                        colored(&liquid_typography().caption1, colors.tertiary_label),
                    );
                }
            }
        },
    );
}

#[composable]
fn RuleTitle(rule: &'static Rule, age: Option<Duration>) {
    Column(
        Modifier::empty().weight(1.0),
        ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(3.0)),
        move || {
            let colors = liquid_colors();
            Text(
                rule.title,
                Modifier::empty(),
                colored(&liquid_typography().headline, colors.label),
            );
            Text(
                rule.about,
                Modifier::empty(),
                colored(&liquid_typography().footnote, colors.secondary_label),
            );
            if let Keeps::Young(own) = rule.keeps {
                Text(
                    format!(
                        "Old here: untouched for {}.",
                        age::words(age.unwrap_or(own))
                    ),
                    Modifier::empty(),
                    colored(&liquid_typography().footnote, colors.secondary_label),
                );
            }
        },
    );
}

#[composable]
fn RuleSize(summary: Summary) {
    Column(
        Modifier::empty().width_in(110.0, 160.0),
        ColumnSpec::default()
            .horizontal_alignment(HorizontalAlignment::End)
            .vertical_arrangement(LinearArrangement::SpacedBy(2.0)),
        move || {
            let colors = liquid_colors();
            let total = if summary.programs {
                summary.memory
            } else {
                summary.total
            };
            let size = if summary.done || total > 0 {
                bytes(total)
            } else {
                "…".to_owned()
            };
            Text(
                size,
                Modifier::empty(),
                colored(&liquid_typography().title3, colors.label),
            );
            let count = if summary.programs {
                format!("memory of {}", programs_text(summary.count))
            } else {
                items_text(summary.count)
            };
            let line = if summary.held > 0 {
                format!("{count}, {} stay", summary.held)
            } else {
                count
            };
            Text(
                line,
                Modifier::empty(),
                colored(&liquid_typography().caption1, colors.secondary_label),
            );
        },
    );
}

#[composable]
fn CameBack(last: Sample, left: Sample, now_bytes: Option<u64>) {
    Row(
        Modifier::empty().fill_max_width(),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(8.0)),
        move || {
            let colors = liquid_colors();
            Icon(icons::HISTORY, None, 16.0, colors.secondary_label);
            let when = SystemTime::UNIX_EPOCH + Duration::from_secs(last.at);
            let growth = now_bytes.map_or(String::new(), |now| {
                format!(
                    " It grew by {} since then.",
                    bytes(now.saturating_sub(left.bytes))
                )
            });
            Text(
                format!(
                    "Deleted {} {}.{growth}",
                    bytes(last.bytes),
                    ago(SystemTime::now(), when),
                ),
                Modifier::empty(),
                colored(&liquid_typography().caption1, colors.secondary_label),
            );
        },
    );
}

#[composable]
fn ItemList(store: Handle<Arc<Store>>, items: Rc<Vec<Item>>, ticked: Rc<Vec<bool>>, color: Color) {
    Column(
        Modifier::empty().fill_max_width(),
        ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(4.0)),
        move || {
            // An item with a tick always has a row, so the person sees what goes.
            let mut hidden = 0;
            for (index, (item, ticked)) in items.iter().zip(ticked.iter()).enumerate() {
                if index < SHOWN_ITEMS || (*ticked && item.optional) {
                    ItemRow(store, item.clone(), *ticked, color);
                } else {
                    hidden += 1;
                }
            }
            if hidden > 0 {
                Text(
                    format!("{hidden} smaller items are not shown."),
                    Modifier::empty().padding(8.0),
                    colored(
                        &liquid_typography().caption1,
                        liquid_colors().tertiary_label,
                    ),
                );
            }
        },
    );
}

const SHOWN_ITEMS: usize = 200;

#[composable]
fn NukeButton(
    action: String,
    enabled: bool,
    count: usize,
    all_busy: bool,
    on_click: impl Fn() + 'static,
) {
    let spec = if enabled {
        GlassButtonSpec::destructive()
    } else {
        GlassButtonSpec::plain()
    };
    let on_click = Rc::new(on_click);
    let label_spec = spec.clone();
    GlassButton(
        Modifier::empty(),
        spec,
        move || {
            if enabled {
                on_click();
            }
        },
        move || {
            let label = if enabled {
                action.clone()
            } else if all_busy {
                "All stay".to_owned()
            } else if count > 0 {
                "Nothing ticked".to_owned()
            } else {
                "Nothing to nuke".to_owned()
            };
            let spec = label_spec.clone();
            Row(
                Modifier::empty(),
                RowSpec::default()
                    .vertical_alignment(VerticalAlignment::CenterVertically)
                    .horizontal_arrangement(LinearArrangement::SpacedBy(6.0)),
                move || {
                    if enabled {
                        Icon(
                            icons::FLAME,
                            None,
                            16.0,
                            spec.content_color(&liquid_colors()),
                        );
                    }
                    GlassButtonLabel(label.clone().into(), spec.clone());
                },
            );
        },
    );
}

#[composable]
fn Disclosure(
    store: Handle<Arc<Store>>,
    rule: &'static Rule,
    open: MutableState<BTreeSet<&'static str>>,
    expanded: bool,
    count: usize,
) {
    let colors = liquid_colors();
    Row(
        Modifier::empty()
            .fill_max_width()
            .rounded_corners(10.0)
            .clickable(move |_| {
                let mut next = open.get();
                if !next.remove(rule.id) {
                    next.insert(rule.id);
                }
                open.set(next);
            })
            .padding_symmetric(6.0, 6.0),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(6.0)),
        move || {
            let chevron = if expanded {
                cranpose_liquid::icons::CHEVRON_UP
            } else {
                cranpose_liquid::icons::CHEVRON_DOWN
            };
            Icon(chevron, None, 18.0, colors.accent);
            let label = if expanded {
                "Hide the items".to_owned()
            } else {
                format!(
                    "Show {}",
                    if rule.programs() {
                        programs_text(count)
                    } else {
                        items_text(count)
                    }
                )
            };
            Text(
                label,
                Modifier::empty().weight(1.0),
                colored(&liquid_typography().subheadline, colors.accent),
            );
            if expanded {
                if !rule.one_by_one() {
                    TextAction("Tick all", move || store.get().tick_all(rule.id, true));
                }
                TextAction("Untick all", move || store.get().tick_all(rule.id, false));
            }
        },
    );
}

// A small text that runs `on_click`.
#[composable]
fn TextAction(label: &'static str, on_click: impl Fn() + 'static) {
    let colors = liquid_colors();
    Text(
        label,
        Modifier::empty()
            .rounded_corners(8.0)
            .clickable(move |_| on_click())
            .padding_symmetric(8.0, 4.0),
        colored(&liquid_typography().subheadline, colors.accent),
    );
}

/// The app icon: the broom on an orange rounded square, drawn at `side`
/// points. The icon robot renders it into assets/icon.png.
#[composable]
pub fn AppIconArt(side: f32) {
    let corner = side * 0.225;
    Box(
        Modifier::empty().size_points(side, side),
        BoxSpec::default().content_alignment(Alignment::CENTER),
        move || {
            Canvas(Modifier::empty().size_points(side, side), move |draw| {
                let size = draw.size();
                draw.draw_round_rect(
                    Brush::linear_gradient_range(
                        vec![
                            Color::from_rgb_u8(255, 149, 64),
                            Color::from_rgb_u8(240, 68, 56),
                        ],
                        Point::new(0.0, 0.0),
                        Point::new(size.width, size.height),
                    ),
                    CornerRadii::uniform(corner),
                );
            });
            Icon(icons::BROOM, None, side * 0.58, Color::WHITE);
        },
    );
}

#[composable]
fn ItemRow(store: Handle<Arc<Store>>, item: Item, ticked: bool, color: Color) {
    let colors = liquid_colors();
    let id = item.id.clone();
    let now = SystemTime::now();
    Row(
        Modifier::empty()
            .fill_max_width()
            .rounded_corners(10.0)
            .background(colors.secondary_fill.with_alpha(0.35))
            .padding_symmetric(12.0, 8.0),
        RowSpec::default()
            .vertical_alignment(VerticalAlignment::CenterVertically)
            .horizontal_arrangement(LinearArrangement::SpacedBy(12.0)),
        move || {
            let id = id.clone();
            if item.busy.is_some() {
                Box(
                    Modifier::empty().size_points(24.0, 24.0),
                    BoxSpec::default().content_alignment(Alignment::CENTER),
                    || {
                        Icon(icons::WARNING, None, 18.0, liquid_colors().warning);
                    },
                );
            } else {
                LiquidCheckbox(Modifier::empty(), ticked, move |_| {
                    store.get().tick(&id, !ticked)
                });
            }
            let item = item.clone();
            Column(
                Modifier::empty().weight(1.0),
                ColumnSpec::default().vertical_arrangement(LinearArrangement::SpacedBy(1.0)),
                move || {
                    Text(
                        item.label.clone(),
                        Modifier::empty(),
                        colored(&liquid_typography().callout, colors.label),
                    );
                    if !item.detail.is_empty() {
                        Text(
                            item.detail.clone(),
                            Modifier::empty(),
                            colored(&liquid_typography().caption2, colors.tertiary_label),
                        );
                    }
                    if let Some(note) = item.note.clone() {
                        Text(
                            note,
                            Modifier::empty(),
                            colored(&liquid_typography().caption1, colors.secondary_label),
                        );
                    }
                    if let Some(busy) = item.busy.clone() {
                        Text(
                            format!("Stays: {busy}"),
                            Modifier::empty(),
                            colored(&liquid_typography().caption1, colors.warning),
                        );
                    } else if let Some(used) = item.in_use.clone() {
                        Text(
                            if ticked {
                                format!("In use: {used}. It goes all the same.")
                            } else {
                                format!("In use: {used}. It stays without a tick.")
                            },
                            Modifier::empty(),
                            colored(&liquid_typography().caption1, colors.warning),
                        );
                    }
                },
            );
            if let Some(newest) = item.newest {
                Text(
                    ago(now, newest),
                    Modifier::empty(),
                    colored(&liquid_typography().caption1, colors.tertiary_label),
                );
            }
            Text(
                bytes(if matches!(item.action, Action::Stop { .. }) {
                    item.memory
                } else {
                    item.bytes
                }),
                Modifier::empty().width_in(70.0, 120.0),
                colored(
                    &liquid_typography().callout,
                    if ticked {
                        color
                    } else {
                        colors.secondary_label
                    },
                ),
            );
        },
    );
}

// The rule's size at its last scans, as bars.
#[composable]
fn Sparkline(samples: Vec<u64>, color: Color) {
    let samples: Vec<u64> = samples.iter().rev().take(24).rev().copied().collect();
    let faint = liquid_colors().quaternary_fill;
    Canvas(Modifier::empty().size_points(96.0, 34.0), move |draw| {
        let size = draw.size();
        let slots = 24.0;
        let gap = 2.0;
        let width = (size.width - gap * (slots - 1.0)) / slots;
        let max = samples.iter().copied().max().unwrap_or(0).max(1) as f32;
        for slot in 0..24usize {
            let x = slot as f32 * (width + gap);
            let offset = 24usize.saturating_sub(samples.len());
            let (height, brush) = match slot
                .checked_sub(offset)
                .and_then(|index| samples.get(index))
            {
                Some(&value) => {
                    let share = value as f32 / max;
                    ((size.height * share).max(2.0), Brush::solid(color))
                }
                None => (2.0, Brush::solid(faint)),
            };
            draw.draw_round_rect_at(
                Rect {
                    x,
                    y: size.height - height,
                    width,
                    height,
                },
                brush,
                CornerRadii::uniform(1.5),
            );
        }
    });
}

#[composable]
fn ConfirmNuke(
    store: Handle<Arc<Store>>,
    state: Rc<AppState>,
    confirm: MutableState<Option<&'static str>>,
) {
    // The dialog fades out with the question that it asked, though the
    // delete changes the numbers already.
    let asked = remember(|| RefCell::new(Question::default())).with(|asked| {
        if let Some(rule) = confirm.get().and_then(rules::rule) {
            *asked.borrow_mut() = Question::new(rule, &state);
        }
        asked.borrow().clone()
    });
    let rule_id = asked.rule;
    LiquidAlertDialog(
        confirm.get().is_some(),
        move || confirm.set(None),
        &asked.title,
        &asked.text,
        move |scope| {
            scope.action("Cancel", LiquidAlertRole::Cancel, || {});
            scope.action(asked.verb, LiquidAlertRole::Destructive, move || {
                store.get().nuke(rule_id);
            });
        },
    );
}

// The items that the question names.
const NAMED: usize = 5;

// The first of `names`, then how many more there are.
fn first_names(names: &[String]) -> String {
    let shown = names[..names.len().min(NAMED)].join(", ");
    match names.len().saturating_sub(NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

#[derive(Clone, Default)]
struct Question {
    rule: &'static str,
    /// What the button says.
    verb: &'static str,
    title: String,
    text: String,
}

impl Question {
    fn new(rule: &'static Rule, state: &AppState) -> Self {
        let chosen = state.chosen(rule.id);
        let count = chosen.len();
        if rule.programs() {
            let names: Vec<String> = chosen
                .iter()
                .map(|item| item.label.replace("  ", " "))
                .collect();
            return Self {
                rule: rule.id,
                verb: "Stop",
                title: format!("Stop {}?", programs_text(count)),
                text: format!(
                    "Cransweep asks {} to quit, as the system does before a shutdown: {}. What a \
                     program did not save can be lost. Some programs start again by themselves.",
                    if count == 1 { "it" } else { "them" },
                    first_names(&names)
                ),
            };
        }
        let size = bytes(state.chosen_bytes(rule.id));
        let saves = state
            .chosen(rule.id)
            .iter()
            .filter(|item| item.saves)
            .count();
        let patches = match saves {
            0 => String::new(),
            1 => format!(
                " 1 item holds work without a copy. That work goes to ~/{} as patches first.",
                patch::FOLDER
            ),
            _ => format!(
                " {saves} items hold work without a copy. That work goes to ~/{} as patches first.",
                patch::FOLDER
            ),
        };
        let text = if rule.files() {
            // The person sees once more which files go.
            let names: Vec<String> = chosen.iter().map(|item| item.label.clone()).collect();
            format!(
                "This deletes {size} for good, without the Trash: {}. Each file can be the only \
                 copy.",
                first_names(&names)
            )
        } else {
            format!(
                "This deletes {size} for good, without the Trash.{patches} {}{}",
                rule.about,
                forced(&chosen)
            )
        };
        Self {
            rule: rule.id,
            verb: "Delete",
            title: format!("Delete {} from {}?", items_text(count), rule.title),
            text,
        }
    }
}

// What the person should know of the `chosen` items that are in use, and of
// those that no build makes again.
fn forced(chosen: &[&Item]) -> String {
    let mut text = String::new();
    let used: Vec<String> = chosen
        .iter()
        .filter_map(|item| {
            let used = item.in_use.as_deref()?;
            Some(format!("{} ({used})", item.label.replace("  ", " ")))
        })
        .collect();
    if !used.is_empty() {
        text.push_str(&format!(
            "\n\nIn use now: {}. A build or a program that runs there can fail.",
            first_names(&used)
        ));
    }
    let beside: Vec<String> = chosen
        .iter()
        .filter(|item| matches!(item.action, Action::RemoveBeside { .. }))
        .map(|item| item.label.replace("  ", " "))
        .collect();
    if !beside.is_empty() {
        text.push_str(&format!(
            "\n\nNo build makes this again: {}.",
            first_names(&beside)
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_stays_in_its_line() {
        assert_eq!(mark_start(100.0, 64.0, 400.0), 68.0);
        assert_eq!(mark_start(10.0, 64.0, 400.0), 0.0);
        assert_eq!(mark_start(390.0, 64.0, 400.0), 336.0);
        // The window is narrower than the mark.
        assert_eq!(mark_start(10.0, 96.0, 40.0), 0.0);
    }

    #[test]
    fn the_question_names_what_is_in_use_and_what_no_build_makes() {
        let folder = std::path::PathBuf::from("/a/app/target");
        let build = Item::new(
            "builds",
            "/a/app/target",
            "app  Cargo target",
            Action::RemoveBuild {
                folder: folder.clone(),
                parts: vec![folder.clone()],
            },
        );
        assert_eq!(forced(&[&build]), "");
        let build = build.in_use(Some("zsh uses it".to_owned()));
        let result = Item::new(
            "builds",
            "/a/app/target/verified",
            "app  verified in target",
            Action::RemoveBeside {
                paths: vec![folder.join("verified")],
                folder,
            },
        );
        let text = forced(&[&build, &result]);
        assert!(text.contains("In use now: app Cargo target (zsh uses it)."));
        assert!(text.contains("No build makes this again: app verified in target."));
        let many: Vec<String> = (1..8).map(|number| number.to_string()).collect();
        assert_eq!(first_names(&many), "1, 2, 3, 4, 5 and 2 more");
    }
}
