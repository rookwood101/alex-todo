//! Headless integration tests for the app shell (task 170).
//!
//! Each test drives the real [RustboardApp] with an egui context and a private
//! SQLite board in target/test-tmp. No window, no network and no live model.

use eframe::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2,
};

use crate::app::RustboardApp;
use crate::command::{Actor, Command};
use crate::config::Config;
use crate::model::{Board, Status};
use crate::store::{StorePaths, schema, scratch_dir};
use crate::theme;

const FRAME_SECONDS: f64 = 1.0 / 60.0;
/// Ctrl as egui-winit reports it on Windows (ctrl and command both set).
const CTRL: Modifiers = Modifiers {
    alt: false,
    ctrl: true,
    shift: false,
    mac_cmd: false,
    command: true,
};

struct Headless {
    ctx: Context,
    app: RustboardApp,
    screen: Rect,
    time: f64,
    modifiers: Modifiers,
}

impl Headless {
    fn new(name: &str) -> Self {
        Self::with_paths(StorePaths::from_home(scratch_dir(name)))
    }

    fn with_paths(paths: StorePaths) -> Self {
        let ctx = Context::default();
        theme::apply(&ctx);
        let app = RustboardApp::for_test(paths, ctx.clone());
        let mut headless = Self {
            ctx,
            app,
            screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)),
            time: 0.0,
            modifiers: Modifiers::NONE,
        };
        headless.run_frame(Vec::new());
        headless
    }

    fn run_frame(&mut self, mut events: Vec<Event>) {
        events.insert(0, Event::ModifiersChanged(self.modifiers));
        self.time += FRAME_SECONDS;
        let raw = RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let Self { ctx, app, .. } = self;
        let mut output = ctx.run_ui(raw, |ui| app.show_ui(ui));
        output.textures_delta.clear();
    }

    /// Run one frame and return the shapes it painted.
    fn frame_shapes(&mut self) -> Vec<egui::epaint::ClippedShape> {
        self.time += FRAME_SECONDS;
        let raw = RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.time),
            focused: true,
            ..Default::default()
        };
        let Self { ctx, app, .. } = self;
        let mut output = ctx.run_ui(raw, |ui| app.show_ui(ui));
        output.textures_delta.clear();
        output.shapes
    }

    fn key(&mut self, key: Key) {
        self.key_with(key, Modifiers::NONE);
    }

    fn key_with(&mut self, key: Key, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.run_frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.modifiers = Modifiers::NONE;
        self.run_frame(Vec::new());
    }

    fn pointer(&mut self, pos: Pos2, pressed: bool, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.run_frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            },
        ]);
    }

    /// Press and release at one point, then settle one frame. The time step
    /// keeps two clicks from counting as a double-click.
    fn click_with(&mut self, pos: Pos2, modifiers: Modifiers) {
        self.time += 1.0;
        self.pointer(pos, true, modifiers);
        self.pointer(pos, false, modifiers);
        self.run_frame(Vec::new());
    }

    fn click(&mut self, pos: Pos2) {
        self.click_with(pos, Modifiers::NONE);
    }

    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.time += 1.0;
        self.pointer(from, true, Modifiers::NONE);
        for step in 1..=4 {
            let t = step as f32 / 4.0;
            self.run_frame(vec![Event::PointerMoved(from + (to - from) * t)]);
        }
        self.pointer(to, false, Modifiers::NONE);
        self.run_frame(Vec::new());
    }

    fn type_text(&mut self, text: &str) {
        self.run_frame(vec![Event::Text(text.to_owned())]);
    }

    fn note_rect(&self, id: &str) -> Rect {
        self.app
            .view
            .screen_rect_for(&self.app.board, id, self.app.canvas_rect)
            .expect("note is on screen")
    }

    /// A canvas point outside `avoid` that no floating panel covers.
    fn empty_point(&self, avoid: Rect) -> Pos2 {
        let canvas = self.app.canvas_rect;
        let candidates = [
            pos2(avoid.min.x - 60.0, avoid.center().y),
            pos2(avoid.center().x, avoid.min.y - 40.0),
            pos2(avoid.max.x + 60.0, avoid.center().y),
            pos2(avoid.center().x, avoid.max.y + 40.0),
        ];
        candidates
            .into_iter()
            .find(|point| {
                canvas.contains(*point)
                    && self
                        .ctx
                        .layer_id_at(*point)
                        .is_none_or(|layer| layer.order == eframe::egui::Order::Background)
            })
            .expect("an empty canvas point")
    }

    fn note_ids(&self) -> Vec<String> {
        self.app
            .board
            .notes
            .iter()
            .map(|note| note.id.clone())
            .collect()
    }
}

fn add_note(app: &mut RustboardApp, text: &str) {
    app.apply_commands(
        vec![Command::AddNote {
            text: text.to_owned(),
            container: None,
            at_root: true,
            parent: None,
            due: None,
            remind: None,
            important: false,
            source: "test".to_owned(),
        }],
        "test",
    )
    .expect("add note");
}

fn external_add(paths: &StorePaths, text: &str) {
    let mut store = schema::open_board(paths).expect("second connection");
    store
        .apply(
            &[Command::AddNote {
                text: text.to_owned(),
                container: None,
                at_root: true,
                parent: None,
                due: None,
                remind: None,
                important: false,
                source: "agent".to_owned(),
            }],
            Actor::Agent,
            Some("external"),
        )
        .expect("external write");
}

#[test]
fn capture_through_the_composer_creates_a_db_row() {
    let mut headless = Headless::new("app-capture");
    headless.app.composer.set_text("buy milk tomorrow");
    headless.app.composer.request_focus();
    headless.run_frame(Vec::new());
    headless.key(Key::Enter);
    headless.run_frame(Vec::new());

    let inbox = headless
        .app
        .board
        .inbox()
        .expect("capture creates the Inbox")
        .clone();
    let notes: Vec<_> = headless
        .app
        .board
        .notes
        .iter()
        .filter(|note| !note.inbox)
        .collect();
    assert_eq!(notes.len(), 1, "composer Enter creates one note");
    let note = notes[0];
    assert_eq!(note.text, "buy milk");
    assert_eq!(
        note.parent.as_ref(),
        Some(&inbox.id),
        "it lands in the Inbox"
    );
    assert!(note.due.is_some(), "capture chips were applied");

    let stored = Board::load(headless.app.store.as_ref().expect("store").connection())
        .expect("stored board");
    assert_eq!(stored.notes.len(), 2, "the note and the Inbox");
}

#[test]
fn an_external_commit_reloads_the_board() {
    let mut headless = Headless::new("app-external");
    add_note(&mut headless.app, "mine");
    let paths = headless.app.paths.clone();
    external_add(&paths, "from another connection");

    headless.app.poll_for_test();
    assert_eq!(headless.app.board.notes.len(), 2);
    assert!(
        headless
            .app
            .board
            .notes
            .iter()
            .any(|note| note.text == "from another connection"),
        "the external note is visible"
    );
}

#[test]
fn a_focused_editor_defers_the_reload_until_it_closes() {
    let mut headless = Headless::new("app-defer");
    add_note(&mut headless.app, "editing");
    let id = headless.app.board.notes[0].id.clone();
    headless.app.view.edit_note(&headless.app.board, id);

    let paths = headless.app.paths.clone();
    external_add(&paths, "external while editing");

    headless.app.poll_for_test();
    assert!(headless.app.reload_deferred, "the reload is deferred");
    assert_eq!(
        headless.app.board.notes.len(),
        1,
        "the board did not reload under the editor"
    );

    headless.app.view.stop_editing();
    headless.app.poll_for_test();
    assert!(!headless.app.reload_deferred);
    assert_eq!(headless.app.board.notes.len(), 2);
}

#[test]
fn undo_and_redo_round_trip_through_the_store() {
    let mut headless = Headless::new("app-undo");
    add_note(&mut headless.app, "reversible");
    assert_eq!(headless.app.board.notes.len(), 1);

    headless.app.undo();
    assert!(headless.app.board.notes.is_empty(), "undo removed the note");

    headless.app.redo();
    assert_eq!(headless.app.board.notes.len(), 1, "redo restored the note");
    assert_eq!(headless.app.board.notes[0].text, "reversible");
}

#[test]
fn a_leftover_board_ron_is_ignored() {
    let paths = StorePaths::from_home(scratch_dir("app-legacy"));
    std::fs::create_dir_all(paths.home()).expect("home");
    let legacy = paths.home().join("board.ron");
    std::fs::write(&legacy, "this is the old RON board").expect("legacy file");

    let headless = Headless::with_paths(paths);
    assert!(headless.app.board.notes.is_empty());
    assert_eq!(
        std::fs::read_to_string(&legacy).expect("legacy file survives"),
        "this is the old RON board",
        "the app never touches the old state file"
    );
}

#[test]
fn a_click_selects_and_a_second_click_edits() {
    let mut headless = Headless::new("app-click-select");
    add_note(&mut headless.app, "first");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    let center = headless.note_rect(&id).center();

    headless.click(center);
    assert_eq!(headless.app.view.selected, vec![id.clone()]);
    assert!(!headless.app.view.is_editing(), "one click only selects");

    headless.click(center);
    assert_eq!(headless.app.view.editing_note(), Some(&id));
}

#[test]
fn escape_saves_the_edit_then_clears_the_selection() {
    let mut headless = Headless::new("app-escape-saves");
    add_note(&mut headless.app, "old");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.edit_note(&headless.app.board, id.clone());
    headless.run_frame(Vec::new());
    headless.run_frame(Vec::new());
    headless.type_text(" text");

    headless.key(Key::Escape);
    assert!(!headless.app.view.is_editing());
    assert_eq!(headless.app.board.note(&id).expect("note").text, "old text");
    assert_eq!(
        headless.app.view.selected,
        vec![id],
        "the first Escape only leaves the editor"
    );

    headless.key(Key::Escape);
    assert!(headless.app.view.selected.is_empty());
}

#[test]
fn delete_removes_the_selection_and_undo_restores_it() {
    let mut headless = Headless::new("app-delete");
    add_note(&mut headless.app, "doomed");
    add_note(&mut headless.app, "keep");
    headless.run_frame(Vec::new());
    let doomed = headless
        .app
        .board
        .notes
        .iter()
        .find(|note| note.text == "doomed")
        .expect("note")
        .id
        .clone();
    headless.click(headless.note_rect(&doomed).center());
    headless.key(Key::Delete);
    assert_eq!(headless.app.board.notes.len(), 1);
    assert!(headless.app.board.note(&doomed).is_none());

    headless.key_with(Key::Z, CTRL);
    assert!(
        headless.app.board.note(&doomed).is_some(),
        "undo restores it"
    );
}

#[test]
fn backspace_also_deletes_but_not_while_editing() {
    let mut headless = Headless::new("app-backspace");
    add_note(&mut headless.app, "text");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    let center = headless.note_rect(&id).center();

    headless.click(center);
    headless.click(center);
    assert!(headless.app.view.is_editing());
    headless.key(Key::Backspace);
    headless.key(Key::Delete);
    assert_eq!(headless.app.board.notes.len(), 1, "keys edit the text");

    headless.key(Key::Escape);
    headless.key(Key::Backspace);
    assert!(headless.app.board.notes.is_empty());
}

#[test]
fn a_box_drag_and_shift_click_build_a_multi_selection() {
    let mut headless = Headless::new("app-marquee");
    add_note(&mut headless.app, "a");
    add_note(&mut headless.app, "b");
    headless.run_frame(Vec::new());
    let ids = headless.note_ids();
    let first = headless.note_rect(&ids[0]);
    let second = headless.note_rect(&ids[1]);
    let all = first.union(second);

    headless.drag(all.min - vec2(20.0, 20.0), all.max + vec2(20.0, 20.0));
    let mut selected = headless.app.view.selected.clone();
    selected.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(selected, expected, "the box selects both notes");

    headless.click(first.center());
    assert_eq!(
        headless.app.view.selected.len(),
        2,
        "clicking a member keeps the group"
    );
    headless.click_with(first.center(), Modifiers::SHIFT);
    assert_eq!(headless.app.view.selected, vec![ids[1].clone()]);

    let empty = headless.empty_point(all);
    headless.click(empty);
    assert!(headless.app.view.selected.is_empty(), "empty canvas clears");
}

#[test]
fn the_checkbox_completes_a_note_that_stays_visible() {
    let mut headless = Headless::new("app-checkbox");
    add_note(&mut headless.app, "task");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    let checkbox = headless
        .app
        .view
        .checkbox_center_for(&headless.app.board, &id, headless.app.canvas_rect)
        .expect("checkbox");

    headless.click(checkbox);
    let note = headless.app.board.note(&id).expect("note");
    assert_eq!(note.status, Status::Done);
    assert!(
        !headless.app.view.is_editing(),
        "the checkbox does not edit"
    );
    assert!(
        headless
            .app
            .view
            .screen_rect_for(&headless.app.board, &id, headless.app.canvas_rect)
            .is_some(),
        "a done note stays on the board"
    );

    headless.click(checkbox);
    assert_eq!(
        headless.app.board.note(&id).expect("note").status,
        Status::Open
    );
}

#[test]
fn ctrl_enter_toggles_done_on_the_selection() {
    let mut headless = Headless::new("app-ctrl-enter");
    add_note(&mut headless.app, "a");
    add_note(&mut headless.app, "b");
    headless.run_frame(Vec::new());
    headless.key_with(Key::A, CTRL);
    headless.key_with(Key::Enter, CTRL);
    assert!(
        headless
            .app
            .board
            .notes
            .iter()
            .all(|note| note.status == Status::Done)
    );
    assert!(!headless.app.view.is_editing(), "Ctrl+Enter is not Enter");
    headless.key_with(Key::Enter, CTRL);
    assert!(
        headless
            .app
            .board
            .notes
            .iter()
            .all(|note| note.status == Status::Open)
    );
}

#[test]
fn hide_done_removes_done_notes_and_is_saved() {
    let mut headless = Headless::new("app-hide-done");
    add_note(&mut headless.app, "task");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless
        .app
        .apply_commands(vec![Command::Complete { id: id.clone() }], "test");
    headless.app.set_hide_done(true);
    headless.run_frame(Vec::new());
    assert!(headless.app.view.selected.is_empty());
    headless.key_with(Key::A, CTRL);
    assert!(
        headless.app.view.selected.is_empty(),
        "hidden notes cannot be selected"
    );
    let (config, _) = Config::load_for(&headless.app.paths);
    assert!(config.hide_done);
}

#[test]
fn ctrl_g_wraps_the_selection_and_edits_the_new_container() {
    let mut headless = Headless::new("app-ctrl-g");
    add_note(&mut headless.app, "a");
    add_note(&mut headless.app, "b");
    headless.run_frame(Vec::new());
    let ids = headless.note_ids();
    headless.key_with(Key::A, CTRL);
    headless.key_with(Key::G, CTRL);

    let container = headless
        .app
        .board
        .notes
        .iter()
        .find(|note| !ids.contains(&note.id))
        .expect("a new container")
        .id
        .clone();
    for id in &ids {
        assert_eq!(
            headless.app.board.note(id).expect("note").parent.as_ref(),
            Some(&container)
        );
    }
    assert_eq!(headless.app.view.editing_note(), Some(&container));

    headless.key(Key::Escape);
    headless.app.view.select_only(container.clone());
    headless.key_with(
        Key::G,
        Modifiers {
            shift: true,
            ..CTRL
        },
    );
    assert!(headless.app.board.note(&container).is_none(), "ungrouped");
    for id in &ids {
        assert_eq!(headless.app.board.note(id).expect("note").parent, None);
    }
}

#[test]
fn ctrl_i_toggles_importance() {
    let mut headless = Headless::new("app-ctrl-i");
    add_note(&mut headless.app, "a");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.select_only(id.clone());
    headless.key_with(Key::I, CTRL);
    assert!(headless.app.board.note(&id).expect("note").important);
    headless.key_with(Key::I, CTRL);
    assert!(!headless.app.board.note(&id).expect("note").important);
}

#[test]
fn typing_a_hash_offers_containers_and_tab_accepts() {
    let mut headless = Headless::new("app-autocomplete");
    headless.app.apply_commands(
        vec![Command::AddNote {
            text: "milk".to_owned(),
            parent: None,
            container: Some("Home".to_owned()),
            at_root: false,
            due: None,
            remind: None,
            important: false,
            source: "test".to_owned(),
        }],
        "test",
    );
    headless.app.composer.request_focus();
    headless.run_frame(Vec::new());
    headless.run_frame(Vec::new());
    headless.type_text("buy #ho");
    headless.run_frame(Vec::new());
    headless.key(Key::Tab);
    assert_eq!(headless.app.composer.text(), "buy #Home ");
    assert_eq!(
        headless.app.composer.mode(),
        crate::ui::composer::ComposerMode::Capture,
        "Tab accepted the suggestion instead of switching mode"
    );
    headless.key(Key::Tab);
    assert_eq!(
        headless.app.composer.mode(),
        crate::ui::composer::ComposerMode::Agent,
        "with no suggestion open, Tab switches mode again"
    );
}

#[test]
fn dragging_a_leaf_handle_onto_another_note_links_them() {
    let mut headless = Headless::new("app-link-drag");
    add_note(&mut headless.app, "from");
    add_note(&mut headless.app, "to");
    headless.run_frame(Vec::new());
    let ids = headless.note_ids();
    let (from, to) = {
        let first = headless.note_rect(&ids[0]);
        let second = headless.note_rect(&ids[1]);
        if first.left() < second.left() {
            (ids[0].clone(), ids[1].clone())
        } else {
            (ids[1].clone(), ids[0].clone())
        }
    };
    let source = headless.note_rect(&from);
    let handle = pos2(source.right(), source.center().y);
    headless.drag(handle, headless.note_rect(&to).center());

    let edges = &headless.app.board.edges;
    assert_eq!(edges.len(), 1, "one arrow was created");
    assert_eq!(edges[0].from, from);
    assert_eq!(edges[0].to, to);
    assert!(
        headless
            .app
            .board
            .note(&from)
            .expect("note")
            .parent
            .is_none(),
        "the handle drag did not move the note"
    );
}

#[test]
fn ctrl_d_opens_the_due_popover_and_a_quick_pick_sets_due_and_reminder() {
    let mut headless = Headless::new("app-due-popover");
    add_note(&mut headless.app, "task");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.select_only(id.clone());
    headless.key_with(Key::D, CTRL);
    headless.run_frame(Vec::new());
    headless.type_text("tomorrow 4pm");
    headless.key(Key::Enter);
    let note = headless.app.board.note(&id).expect("note").clone();
    let due = note.due.expect("due set from the popover");
    assert!(due.local.ends_with("T16:00:00"), "{}", due.local);
    assert_eq!(note.remind, Some(due), "the reminder follows the due date");
    assert!(!headless.app.view.is_editing());
}

#[test]
fn an_invalid_config_falls_back_to_defaults() {
    let paths = StorePaths::from_home(scratch_dir("app-config"));
    std::fs::create_dir_all(paths.home()).expect("home");
    std::fs::write(paths.home().join("config.json"), "{ not json").expect("bad config");
    let headless = Headless::with_paths(paths);
    assert_eq!(headless.app.config, Config::default());
}

#[test]
fn an_unopenable_board_shows_an_error_screen_instead_of_panicking() {
    let root = scratch_dir("app-broken");
    let blocker = root.join("home");
    std::fs::write(&blocker, b"a file where the home folder should be").expect("blocker");
    let paths = StorePaths::from_home(&blocker);
    let ctx = Context::default();
    theme::apply(&ctx);
    let app = RustboardApp::for_test(paths, ctx.clone());
    assert!(app.store.is_none());
    assert!(app.store_error.is_some());
}

#[test]
fn the_chat_panel_shows_only_in_agent_mode() {
    let mut headless = Headless::new("app-chat-visibility");
    assert!(!headless.app.chat_visible(), "Capture mode hides the chat");
    headless.app.composer.request_focus();
    headless.run_frame(Vec::new());
    headless.run_frame(Vec::new());
    headless.key(Key::Tab);
    assert_eq!(
        headless.app.composer.mode(),
        crate::ui::composer::ComposerMode::Agent
    );
    assert!(headless.app.chat_visible(), "Agent mode shows the chat");
    headless.key(Key::Tab);
    assert!(
        !headless.app.chat_visible(),
        "back in Capture mode it hides"
    );
    headless.app.chat.busy = true;
    assert!(
        headless.app.chat_visible(),
        "a running turn keeps it visible"
    );
}

#[test]
fn the_edited_note_can_be_dragged_by_its_margin_and_stays_in_edit_mode() {
    let mut headless = Headless::new("app-drag-while-editing");
    add_note(&mut headless.app, "moving");
    add_note(&mut headless.app, "target");
    headless.run_frame(Vec::new());
    let find = |headless: &Headless, text: &str| {
        headless
            .app
            .board
            .notes
            .iter()
            .find(|note| note.text == text)
            .expect("note")
            .id
            .clone()
    };
    let moving = find(&headless, "moving");
    let target = find(&headless, "target");
    headless
        .app
        .view
        .edit_note(&headless.app.board, moving.clone());
    headless.run_frame(Vec::new());
    headless.run_frame(Vec::new());
    headless.type_text(" note");

    // The top margin of the card is outside the text editor.
    let rect = headless.note_rect(&moving);
    let margin = pos2(rect.center().x, rect.min.y + 4.0);
    let onto = headless.note_rect(&target).center();
    headless.drag(margin, onto);
    headless.run_frame(Vec::new());

    let note = headless.app.board.note(&moving).expect("note");
    assert_eq!(note.parent.as_deref(), Some(target.as_str()));
    assert_eq!(headless.app.view.editing_note(), Some(&moving));

    headless.type_text("!");
    headless.key(Key::Escape);
    assert_eq!(
        headless.app.board.note(&moving).expect("note").text,
        "moving note!"
    );
}

#[test]
fn ctrl_n_adds_inside_the_selected_note_or_else_in_the_inbox() {
    let mut headless = Headless::new("app-new-note-in-selection");
    add_note(&mut headless.app, "parent");
    headless.run_frame(Vec::new());
    let parent = headless
        .app
        .board
        .notes
        .iter()
        .find(|note| note.text == "parent")
        .expect("note")
        .id
        .clone();
    headless.app.view.select_only(parent.clone());
    headless.key_with(Key::N, CTRL);
    let child = headless.app.view.editing_note().cloned().expect("editing");
    assert_eq!(
        headless
            .app
            .board
            .note(&child)
            .expect("note")
            .parent
            .as_deref(),
        Some(parent.as_str())
    );

    headless.key(Key::Escape);
    headless.key(Key::Escape);
    assert!(headless.app.view.selected.is_empty());
    headless.key_with(Key::N, CTRL);
    let loose = headless.app.view.editing_note().cloned().expect("editing");
    let inbox = headless
        .app
        .board
        .notes
        .iter()
        .find(|n| n.inbox)
        .expect("inbox");
    assert_eq!(
        headless
            .app
            .board
            .note(&loose)
            .expect("note")
            .parent
            .as_deref(),
        Some(inbox.id.as_str())
    );
}

#[test]
fn typing_with_a_note_selected_opens_the_editor_and_appends() {
    let mut headless = Headless::new("app-type-to-edit");
    add_note(&mut headless.app, "milk");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.click(headless.note_rect(&id).center());
    assert!(!headless.app.view.is_editing());

    headless.type_text(" ");
    assert!(
        !headless.app.view.is_editing(),
        "Space alone pans, it does not edit"
    );

    headless.type_text("&");
    assert_eq!(headless.app.view.editing_note(), Some(&id));
    headless.run_frame(Vec::new());
    headless.type_text(" eggs");
    headless.key(Key::Escape);
    assert_eq!(
        headless.app.board.note(&id).expect("note").text,
        "milk& eggs"
    );
}

#[test]
fn a_containers_plus_button_adds_a_note_inside_it_and_edits_it() {
    let mut headless = Headless::new("app-container-plus");
    add_note(&mut headless.app, "project");
    headless.run_frame(Vec::new());
    let project = headless
        .app
        .board
        .notes
        .iter()
        .find(|note| note.text == "project")
        .expect("note")
        .id
        .clone();
    headless.app.new_note_in(Some(project.clone()));
    headless.key(Key::Escape);
    headless.key(Key::Escape);
    let children_before = headless
        .app
        .board
        .notes
        .iter()
        .filter(|note| note.parent.as_deref() == Some(project.as_str()))
        .count();

    let plus = headless
        .app
        .view
        .add_button_center_for(&headless.app.board, &project, headless.app.canvas_rect)
        .expect("plus on screen");
    headless.click(plus);

    let new = headless.app.view.editing_note().cloned().expect("editing");
    assert_eq!(
        headless
            .app
            .board
            .note(&new)
            .expect("note")
            .parent
            .as_deref(),
        Some(project.as_str())
    );
    let children_after = headless
        .app
        .board
        .notes
        .iter()
        .filter(|note| note.parent.as_deref() == Some(project.as_str()))
        .count();
    assert_eq!(children_after, children_before + 1);
}

#[test]
fn a_calendar_day_click_sets_the_due_date_at_the_chosen_time() {
    let mut headless = Headless::new("app-due-calendar");
    add_note(&mut headless.app, "task");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.select_only(id.clone());
    headless.key_with(Key::D, CTRL);
    headless.run_frame(Vec::new());
    let (day, rect) = crate::ui::calendar::drawn_day(15).expect("calendar drawn");
    headless.click(rect.center());
    let note = headless.app.board.note(&id).expect("note").clone();
    let due = note.due.expect("due set from the calendar");
    assert_eq!(due.local, format!("{day}T09:00:00"));
}

#[test]
fn ctrl_shift_enter_closes_the_selection_without_doing_it() {
    let mut headless = Headless::new("app-close-not-done");
    add_note(&mut headless.app, "won't do");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.select_only(id.clone());
    headless.key_with(
        Key::Enter,
        Modifiers {
            shift: true,
            ..CTRL
        },
    );
    let note = headless.app.board.note(&id).expect("note");
    assert_eq!(note.status, Status::Done);
    assert!(note.closed);
}

#[test]
fn an_attached_image_shows_as_a_thumbnail_and_can_be_removed_and_undone() {
    let mut headless = Headless::new("app-attach-image");
    add_note(&mut headless.app, "receipt");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();

    let source = scratch_dir("app-attach-image-src").join("scan.png");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("dir");
    image::RgbaImage::from_pixel(40, 20, image::Rgba([200, 30, 30, 255]))
        .save(&source)
        .expect("write png");

    headless.app.attach_files(Some(id.clone()), &[source]);
    headless.run_frame(Vec::new());
    let note = headless.app.board.note(&id).expect("note").clone();
    assert_eq!(note.attachments.len(), 1);
    assert_eq!(note.attachments[0].name, "scan.png");
    let stored = crate::attach::stored_path(
        &crate::attach::dir_for_db(headless.app.paths.db()),
        &note.attachments[0],
    );
    assert!(stored.exists(), "the file is copied into the board folder");
    assert!(
        headless.app.view.has_thumbnail(&note.attachments[0].file),
        "the image decoded into a thumbnail"
    );

    headless
        .app
        .apply_commands(
            vec![Command::Detach {
                id: id.clone(),
                file: note.attachments[0].file.clone(),
            }],
            "test",
        )
        .expect("detach");
    assert!(
        headless
            .app
            .board
            .note(&id)
            .expect("note")
            .attachments
            .is_empty()
    );
    headless.app.undo();
    assert_eq!(
        headless
            .app
            .board
            .note(&id)
            .expect("note")
            .attachments
            .len(),
        1
    );
}

#[test]
fn files_attached_with_no_target_become_a_new_inbox_note() {
    let mut headless = Headless::new("app-attach-loose");
    let source = scratch_dir("app-attach-loose-src").join("minutes.txt");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("dir");
    std::fs::write(&source, "hello").expect("write");
    headless.app.attach_files(None, &[source]);
    let note = headless
        .app
        .board
        .notes
        .iter()
        .find(|note| note.text == "minutes.txt")
        .expect("new note named after the file");
    assert_eq!(note.attachments.len(), 1);
    let inbox = headless
        .app
        .board
        .notes
        .iter()
        .find(|n| n.inbox)
        .expect("inbox");
    assert_eq!(note.parent.as_deref(), Some(inbox.id.as_str()));
}

#[test]
fn clicking_a_link_in_a_note_opens_it_and_plain_text_still_selects() {
    let mut headless = Headless::new("app-click-link");
    add_note(&mut headless.app, "docs https://example.com/page here");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    let on_link = headless
        .app
        .view
        .text_pos_for(&id, "docs https://exa".len())
        .expect("text painted");
    headless.click(on_link);
    assert_eq!(
        headless.app.last_opened.as_deref(),
        Some("https://example.com/page")
    );
    assert!(
        headless.app.view.selected.is_empty(),
        "a link click does not select"
    );

    let on_word = headless
        .app
        .view
        .text_pos_for(&id, 1)
        .expect("text painted");
    headless.app.last_opened = None;
    headless.click(on_word);
    assert_eq!(headless.app.last_opened, None);
    assert_eq!(headless.app.view.selected, vec![id]);
}

#[test]
fn pasted_images_attach_to_the_selected_note_and_all_show() {
    let mut headless = Headless::new("app-paste-image");
    add_note(&mut headless.app, "screenshots");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.select_only(id.clone());
    for colour in [egui::Color32::RED, egui::Color32::BLUE] {
        let image = egui::ColorImage::new([30, 20], vec![colour; 600]);
        headless.run_frame(vec![Event::PasteImage(std::sync::Arc::new(image))]);
    }
    headless.run_frame(Vec::new());
    let note = headless.app.board.note(&id).expect("note").clone();
    assert_eq!(note.attachments.len(), 2, "two different images, two files");
    for attachment in &note.attachments {
        assert!(
            attachment.name.starts_with("Pasted image "),
            "{}",
            attachment.name
        );
        assert!(attachment.file.ends_with(".png"));
        assert!(
            headless.app.view.has_thumbnail(&attachment.file),
            "every image is shown"
        );
    }
}

#[test]
fn the_note_editor_caret_is_drawn_in_the_note_ink() {
    let mut headless = Headless::new("app-caret");
    add_note(&mut headless.app, "caret");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    headless.app.view.edit_note(&headless.app.board, id.clone());
    headless.run_frame(Vec::new());
    headless.type_text("!");
    let note = headless.app.board.note(&id).expect("note");
    let ink = theme::note_palette(note.color.clamp(0, 255) as u8).ink;
    let shapes = headless.frame_shapes();
    let caret = shapes.iter().any(|clipped| {
        matches!(&clipped.shape, egui::Shape::LineSegment { points, stroke }
            if stroke.color == ink && (points[1].y - points[0].y) > 20.0)
    });
    assert!(caret, "a tall caret line in the ink colour is painted");
}

#[test]
#[ignore = "timing probe, run by hand"]
fn zooming_a_board_with_a_very_long_note_stays_fast() {
    let mut headless = Headless::new("app-zoom-speed");
    add_note(
        &mut headless.app,
        &"lots of words in a very long note ".repeat(300),
    );
    for i in 0..10 {
        add_note(&mut headless.app, &format!("note {i} with a few words"));
    }
    headless.run_frame(Vec::new());
    let center = headless.app.canvas_rect.center();
    let start = std::time::Instant::now();
    for step in 0..60 {
        let delta = if step % 20 < 10 { 30.0 } else { -30.0 };
        headless.run_frame(vec![
            Event::PointerMoved(center),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, delta),
                phase: egui::TouchPhase::Move,
                modifiers: Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            },
        ]);
    }
    eprintln!("60 zoom frames: {:?}", start.elapsed());
}

#[test]
fn extreme_zoom_in_and_out_paints_without_trouble() {
    let mut headless = Headless::new("app-extreme-zoom");
    add_note(
        &mut headless.app,
        &"a long note with lots of text ".repeat(200),
    );
    add_note(&mut headless.app, "short");
    headless.run_frame(Vec::new());
    let id = headless.note_ids()[0].clone();
    let center = headless.note_rect(&id).center();
    let canvas = headless.app.canvas_rect;
    for zoom in [1e-5_f32, 0.01, 0.1, 50.0, 5_000.0] {
        let mut camera = headless.app.view.camera();
        let world = camera.screen_to_world(center, canvas);
        camera.zoom = zoom;
        camera.center = [world.x, world.y];
        headless.app.view.set_camera(camera);
        let start = std::time::Instant::now();
        headless.run_frame(Vec::new());
        headless.run_frame(Vec::new());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "zoom {zoom} took {:?}",
            start.elapsed()
        );
    }
}
