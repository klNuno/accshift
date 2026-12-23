//! What a screen reader gets from the app, on the mock: the AccessKit tree
//! of a frame.

use std::time::{Duration, Instant};

use egui::accesskit::{Node, Role, Toggled};
use egui::{pos2, vec2, Event, Key, Modifiers};

use super::scene_tests::Run;
use crate::screens::Screen;

fn open(scene: &str) -> Run {
    let mut run = Run::new(scene, 1.0);
    run.ctx.enable_accesskit();
    run.settle();
    run
}

fn wait(run: &mut Run, ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        run.frame();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn nodes(run: &mut Run) -> Vec<Node> {
    let update = run.frame().platform_output.accesskit_update;
    let nodes = update.expect("AccessKit is on").nodes;
    nodes.into_iter().map(|(_, node)| node).collect()
}

/// The node of `role` named `name`; the value names a `Label`. The name stays
/// out of the message: it may be an account's.
#[track_caller]
fn find(nodes: &[Node], role: Role, name: &str) -> Node {
    let named =
        |n: &&Node| n.role() == role && (n.label() == Some(name) || n.value() == Some(name));
    let node = nodes.iter().find(named);
    node.expect("a node of that role and name").clone()
}

#[test]
fn a_dialog_says_its_title_and_its_message() {
    let mut run = open("dialog-light-100");
    // The empty grid's menu, its only entry.
    run.rclick(pos2(430.0, 400.0));
    run.click(pos2(474.0, 416.0));
    let tree = nodes(&mut run);
    assert!(find(&tree, Role::Dialog, "New folder").is_modal());
    find(&tree, Role::Label, "New folder");
    run.key(Key::Escape);
    // "Forget", in the menu of a card.
    run.rclick(pos2(205.0, 152.0));
    run.click(pos2(240.0, 338.0));
    let tree = nodes(&mut run);
    let dialog = tree
        .iter()
        .find(|n| n.role() == Role::Dialog)
        .expect("the confirm is a dialog");
    let message = dialog.description().expect("its message").to_string();
    let title = dialog.label().expect("its title").to_string();
    assert!(title.contains("main"), "{title}");
    find(&tree, Role::Label, &title);
    find(&tree, Role::Label, &message);
}

#[test]
fn an_empty_result_is_read() {
    let mut run = open("workspace-glass-dark-100");
    run.click(pos2(700.0, 68.0));
    run.send(Event::Text("zzzz".into()));
    run.frame();
    wait(&mut run, 400);
    let text = match &run.screen {
        Screen::App(app) => match app.booted().unwrap().accounts.view.body {
            accshift_app::display::DisplayBody::NoSearchResults(ref text) => {
                text.resolve(accshift_app::i18n::Locale::En)
            }
            ref body => panic!("cards are left: {body:?}"),
        },
        _ => panic!("not the app"),
    };
    find(&nodes(&mut run), Role::Label, &text);
}

/// The focused node is named `name`.
fn reads(run: &mut Run, name: &str) {
    let update = run.frame().platform_output.accesskit_update.unwrap();
    let (_, node) = update
        .nodes
        .iter()
        .find(|(id, _)| *id == update.focus)
        .expect("the focused node");
    assert_eq!(node.label(), Some(name));
}

/// The arrows give the card egui's own focus, so a screen reader follows
/// them; Escape takes it back. That focus does not count Enter twice: the
/// first press arms the card and only the second switches.
#[test]
fn the_arrows_focus_the_card_itself() {
    let mut run = open("workspace-glass-dark-100");
    let focused = |run: &Run| run.ctx.memory(|m| m.focused());
    let on_card = |run: &Run| focused(run).is_some_and(|id| run.workspace().owns(id));
    run.key(Key::ArrowRight);
    assert!(on_card(&run), "focus is on {:?}", focused(&run));
    reads(&mut run, "Smurfs");
    run.key(Key::ArrowRight);
    reads(&mut run, "main");
    run.key(Key::ArrowDown);
    reads(&mut run, "lan party");
    run.key(Key::Escape);
    assert_eq!(focused(&run), None);
    run.key(Key::ArrowRight);
    run.key(Key::ArrowRight);
    run.key(Key::ArrowRight);
    reads(&mut run, "bro's account");
    let switching = |run: &Run| match &run.screen {
        Screen::App(app) => app.booted().unwrap().accounts.loading.loader.switching(),
        _ => panic!("not the app"),
    };
    run.key(Key::Enter);
    wait(&mut run, 400);
    reads(&mut run, "Switch to bro's account");
    assert!(!switching(&run), "one press switched");
    run.key(Key::Enter);
    assert!(switching(&run), "the second press did not switch");
}

/// The rows of the list mount under keys of their own.
#[test]
fn the_arrows_focus_the_row_itself() {
    let mut run = open("list-glass-dark-100");
    run.click(pos2(816.0, 60.0));
    wait(&mut run, 500);
    assert!(run.workspace().list_mode);
    run.key(Key::ArrowDown);
    reads(&mut run, "Smurfs");
    run.key(Key::ArrowDown);
    reads(&mut run, "main");
}

#[test]
fn the_active_and_the_ticked_cards_say_so() {
    let mut run = open("workspace-glass-dark-100");
    let tree = nodes(&mut run);
    assert_eq!(find(&tree, Role::Button, "main").is_selected(), Some(true));
    let other = find(&tree, Role::Button, "alt");
    assert_eq!((other.is_selected(), other.toggled()), (Some(false), None));

    let mut run = open("bulk-edit-glass-dark-100");
    run.click(pos2(119.0, 17.0));
    wait(&mut run, 500);
    let tick = |run: &mut Run| find(&nodes(run), Role::CheckBox, "alt").toggled();
    assert_eq!(tick(&mut run), Some(Toggled::False));
    let (_, x, y, w, h) = run.boxes().into_iter().find(|b| b.0 == "alt").unwrap();
    run.click(pos2(x + w / 2.0, y + h / 2.0));
    assert_eq!(tick(&mut run), Some(Toggled::True));
}

/// Regression: a card scrolled out of the window was a bare button.
#[test]
fn a_card_out_of_the_window_still_says_its_state() {
    let mut run = open("workspace-huge-100");
    let active = |nodes: Vec<Node>| -> Vec<String> {
        nodes
            .iter()
            .filter(|node| node.is_selected() == Some(true) && node.description().is_some())
            .filter_map(|node| node.label().map(str::to_string))
            .collect()
    };
    let shown = active(nodes(&mut run));
    assert_eq!(shown.len(), 1, "{shown:?}");
    run.send(Event::PointerMoved(pos2(430.0, 300.0)));
    run.send(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -3000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    wait(&mut run, 600);
    let (_, _, y, _, h) = run.boxes().into_iter().find(|b| b.0 == shown[0]).unwrap();
    assert!(y + h < 0.0, "the card is still in the window, at {y}");
    assert_eq!(active(nodes(&mut run)), shown);
}

#[test]
fn the_theme_editor_names_its_boxes() {
    let mut run = open("theme-editor-glass-dark-100");
    wait(&mut run, 600);
    run.click(pos2(87.0, 18.0));
    wait(&mut run, 700);
    run.click(pos2(566.0, 376.0));
    wait(&mut run, 600);
    find(&nodes(&mut run), Role::CheckBox, "Translucent surfaces");
    run.send(Event::PointerMoved(pos2(430.0, 220.0)));
    run.send(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -4000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    wait(&mut run, 400);
    find(&nodes(&mut run), Role::MultilineTextInput, "Custom CSS");
}
