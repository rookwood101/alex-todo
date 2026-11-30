//! Board canvas for the SQLite model (task 100).
//!
//! The view turns [model::Board] into layout geometry, paints nested
//! containers, notes and arrows, and turns pointer input into [Command] values.
//! It owns no database handle: the app applies the returned commands through
//! [crate::command::Store::apply] and reloads.
//!
//! Interaction rules:
//! * a click selects a note; a click on an already selected note, a
//!   double-click or Enter opens the inline editor;
//! * Shift+click adds or removes a note or arrow; a left-drag on empty canvas
//!   draws a selection box; Ctrl+A selects every visible note;
//! * Delete or Backspace soft-deletes the selection (subtrees included);
//! * Escape saves and closes the editor, then clears the selection; the app
//!   hides the window only when the board did not use the key;
//! * right-drag, middle-drag or Space+left-drag pans;
//! * root notes pin where they are dropped; child notes reparent when dropped
//!   over a container, otherwise they move to the root; a drop on the note
//!   itself or one of its descendants is rejected;
//! * a hovered or single selected note shows a link handle on its right
//!   border; drag it onto another note to link (a live arrow follows);
//! * right-click an arrow to delete it;
//! * each note has a checkbox; Ctrl+Enter toggles done on the selection; done
//!   notes stay in place with struck-through, muted text and sort after their
//!   open siblings; "Hide done" omits done notes that have no open descendants;
//! * containers show "done/total" for their direct children;
//! * snoozed notes are painted at 35% opacity.

use std::collections::HashMap;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Modifiers, PointerButton, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::camera::Camera;
use crate::command::Command;
use crate::layout::{self, EdgeGeometry, Layout, LayoutNote};
use crate::model::{Board, EdgeId, Note, NoteId, Status};
use crate::theme;
use crate::time::TimeSpec;

/// Opacity used for a snoozed note, per the design steer.
pub const SNOOZE_OPACITY: f32 = 0.35;
/// A drop must move at least this many screen pixels to count as a drag.
const DRAG_THRESHOLD: f32 = 3.0;
/// Hit radius around an arrow, in screen pixels.
const EDGE_HIT_RADIUS: f32 = 10.0;
/// Radius of the link handle drawn on the selected note.
const LINK_HANDLE_RADIUS: f32 = 7.0;
/// Height of a container header in world units (matches the layout engine).
const CONTAINER_HEADER: f32 = 36.0;
/// Side of the done checkbox in world units.
const CHECKBOX_SIZE: f32 = 16.0;

/// Everything the view needs from the app for one frame.
pub struct BoardContext<'a> {
    pub board: &'a Board,
    pub now_utc_ms: i64,
    /// IANA zone used to format deadlines and to build snooze values.
    pub tz: &'a str,
    /// Omit done notes that have no open descendants.
    pub hide_done: bool,
    /// Folder holding the stored attachment files.
    pub attachments_dir: &'a std::path::Path,
}

/// What the frame produced. The app applies the commands in one batch.
#[derive(Clone, Debug)]
pub struct BoardOutput {
    pub commands: Vec<Command>,
    pub canvas_rect: Rect,
    /// True while a note is being edited inline (the app defers reloads).
    pub editing: bool,
    /// Notes the frame asked to delete (roots of the deleted subtrees). The app
    /// uses it to offer Undo.
    pub deleted_notes: usize,
    /// Open the editor on the batch's first new note (a Ctrl+G container).
    pub edit_new_note: bool,
    /// Show the file dialog and attach the picked files to this note.
    pub pick_files_for: Option<NoteId>,
    /// Open this file or URL with the system's default application.
    pub open: Option<String>,
}

impl Default for BoardOutput {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            canvas_rect: Rect::ZERO,
            editing: false,
            deleted_notes: 0,
            edit_new_note: false,
            pick_files_for: None,
            open: None,
        }
    }
}

/// The camera and the interaction state that survives between frames.
pub struct BoardView {
    pub camera: Camera,
    /// Selected notes, in selection order.
    pub selected: Vec<NoteId>,
    /// Selected arrows, in selection order.
    pub selected_edges: Vec<EdgeId>,
    marquee: Option<Marquee>,
    /// The arrow whose right-click menu is open.
    edge_menu: Option<EdgeId>,
    /// The open due-date popover.
    due_editor: Option<DueEditor>,
    /// Targets chosen from a context menu; the popover opens next frame.
    pending_due: Option<Vec<NoteId>>,
    editing: Option<NoteId>,
    edit_buffer: String,
    focus_requested: Option<NoteId>,
    /// Screen rect of the open text editor, from the last paint. A press on
    /// the edited note outside it drags the note instead of moving the caret.
    editor_rect: Option<Rect>,
    fit_requested: bool,
    drag: Option<NoteDrag>,
    link: Option<LinkDrag>,
    drop_plan: Option<DropPlan>,
    /// Pan the camera to this note once it has a rect.
    reveal: Option<NoteId>,
    pan_button: Option<PointerButton>,
    /// Decoded image attachments by stored file name (None = cannot decode).
    thumbnails: HashMap<String, Option<egui::TextureHandle>>,
    /// Each painted note's text layout and screen origin, from the last paint,
    /// so a click can find the link under the pointer.
    body_galleys: HashMap<NoteId, (std::sync::Arc<egui::Galley>, Pos2)>,
}

#[derive(Clone, Debug)]
struct NoteDrag {
    id: NoteId,
    /// Pointer offset from the note's top-left, in world units.
    grab: Vec2,
    moved: bool,
    /// The note was already the only selection when the press started, so a
    /// click without movement opens the editor.
    reselect: bool,
}

/// Where a drag will land, recomputed every frame while dragging.
#[derive(Clone, Debug, PartialEq)]
enum DropPlan {
    /// Append inside this note (it becomes or stays a container).
    Nest { target: NoteId },
    /// Insert among `parent`'s children, before `before` (None = last).
    /// `marker` is the note whose edge shows the insertion line.
    Place {
        parent: Option<NoteId>,
        before: Option<NoteId>,
        marker: NoteId,
        after: bool,
    },
    /// Pin at the root with the dragged note's top-left here (world units).
    Pin { x: f32, y: f32 },
}

/// The due-date popover: a phrase field plus quick picks for `targets`.
#[derive(Clone, Debug)]
struct DueEditor {
    targets: Vec<NoteId>,
    text: String,
    /// Screen position of the popover's top-left corner.
    anchor: Pos2,
    focus: bool,
    /// The month calendar; set up on first show (it needs the board zone).
    calendar: Option<super::calendar::CalendarState>,
}

/// A selection box drawn by a left-drag on empty canvas.
#[derive(Clone, Debug)]
struct Marquee {
    /// Press position in screen coordinates.
    origin: Pos2,
    /// Shift was held: the box adds to the existing selection.
    additive: bool,
    /// The selection when the drag started (kept for additive boxes).
    base: Vec<NoteId>,
}

#[derive(Clone, Debug)]
struct LinkDrag {
    from: NoteId,
}

impl Default for BoardView {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardView {
    pub fn new() -> Self {
        Self {
            camera: Camera::default(),
            selected: Vec::new(),
            selected_edges: Vec::new(),
            marquee: None,
            edge_menu: None,
            due_editor: None,
            pending_due: None,
            editing: None,
            edit_buffer: String::new(),
            focus_requested: None,
            editor_rect: None,
            fit_requested: false,
            drag: None,
            link: None,
            drop_plan: None,
            reveal: None,
            pan_button: None,
            thumbnails: HashMap::new(),
            body_galleys: HashMap::new(),
        }
    }

    /// Frame every note on the next frame.
    pub fn fit_next_frame(&mut self) {
        self.fit_requested = true;
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Stop the inline editor without emitting a command (used by the app when
    /// an external change forces a reload, and by tests).
    pub fn stop_editing(&mut self) {
        self.editing = None;
        self.edit_buffer.clear();
        self.focus_requested = None;
    }

    pub fn editing_note(&self) -> Option<&NoteId> {
        self.editing.as_ref()
    }

    pub fn camera(&self) -> Camera {
        self.camera
    }

    pub fn set_camera(&mut self, camera: Camera) {
        self.camera = camera;
    }

    /// The single selected note, if exactly one note and no arrow is selected.
    pub fn single_selected(&self) -> Option<&NoteId> {
        match (self.selected.as_slice(), self.selected_edges.is_empty()) {
            ([only], true) => Some(only),
            _ => None,
        }
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected.iter().any(|selected| selected == id)
    }

    /// Replace the selection with one note.
    pub fn select_only(&mut self, id: NoteId) {
        self.selected = vec![id];
        self.selected_edges.clear();
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selected_edges.clear();
    }

    fn toggle_note(&mut self, id: NoteId) {
        if let Some(index) = self.selected.iter().position(|selected| *selected == id) {
            self.selected.remove(index);
        } else {
            self.selected.push(id);
        }
    }

    fn toggle_edge(&mut self, id: EdgeId) {
        if let Some(index) = self.selected_edges.iter().position(|edge| *edge == id) {
            self.selected_edges.remove(index);
        } else {
            self.selected_edges.push(id);
        }
    }

    /// Pan to a note on the next frame where it has a rect (new notes).
    pub fn reveal(&mut self, id: NoteId) {
        self.reveal = Some(id);
    }

    /// Clear transient state after a board reload.
    pub fn after_reload(&mut self, board: &Board) {
        self.selected.retain(|id| board.note(id).is_some());
        self.selected_edges.retain(|id| board.edge(id).is_some());
        if let Some(id) = &self.editing
            && board.note(id).is_none()
        {
            self.editing = None;
        }
    }

    /// Start editing a note's text.
    pub fn edit_note(&mut self, board: &Board, id: NoteId) {
        self.select_only(id.clone());
        self.editing = Some(id.clone());
        self.edit_buffer = board
            .note(&id)
            .map(|note| note.text.clone())
            .unwrap_or_default();
        self.focus_requested = Some(id);
    }

    /// Screen rect of a note for the given canvas (test seam for the app tests).
    #[cfg(test)]
    pub(crate) fn screen_rect_for(&self, board: &Board, id: &str, canvas: Rect) -> Option<Rect> {
        Geometry::build(board, 0, false).screen_rect(id, &self.camera, canvas)
    }

    /// The smallest visible note under a screen point (drop target for files).
    pub fn note_at(
        &self,
        board: &Board,
        hide_done: bool,
        pos: Pos2,
        canvas: Rect,
    ) -> Option<NoteId> {
        let geometry = Geometry::build(board, 0, hide_done);
        board
            .notes
            .iter()
            .filter_map(|note| {
                let rect = geometry.screen_rect(&note.id, &self.camera, canvas)?;
                rect.contains(pos)
                    .then(|| (rect.width() * rect.height(), note.id.clone()))
            })
            .min_by(|left, right| left.0.total_cmp(&right.0))
            .map(|(_, id)| id)
    }

    /// Screen position of a byte offset in a note's painted text (test seam).
    #[cfg(test)]
    pub(crate) fn text_pos_for(&self, id: &str, byte: usize) -> Option<Pos2> {
        let (galley, origin) = self.body_galleys.get(id)?;
        let chars = galley.text()[..byte].chars().count();
        let rect = galley.pos_from_cursor(egui::text::CCursor::new(chars));
        Some(*origin + rect.center().to_vec2() + vec2(2.0, 0.0))
    }

    /// True when an attachment decoded into a thumbnail (test seam).
    #[cfg(test)]
    pub(crate) fn has_thumbnail(&self, file: &str) -> bool {
        self.thumbnails.get(file).is_some_and(Option::is_some)
    }

    /// Centre of a container's "+" slot (test seam for the app tests).
    #[cfg(test)]
    pub(crate) fn add_button_center_for(
        &self,
        board: &Board,
        id: &str,
        canvas: Rect,
    ) -> Option<Pos2> {
        let screen = self.screen_rect_for(board, id, canvas)?;
        let inbox = board.note(id).is_some_and(|note| note.inbox);
        Some(
            add_rect(
                header_rect(screen, self.camera.zoom),
                self.camera.zoom,
                inbox,
            )
            .center(),
        )
    }

    /// Centre of a note's done checkbox (test seam for the app tests).
    #[cfg(test)]
    pub(crate) fn checkbox_center_for(
        &self,
        board: &Board,
        id: &str,
        canvas: Rect,
    ) -> Option<Pos2> {
        let screen = self.screen_rect_for(board, id, canvas)?;
        Some(checkbox_rect(header_rect(screen, self.camera.zoom), self.camera.zoom).center())
    }

    /// Draw the board and return the commands the input produced.
    pub fn show(&mut self, ui: &mut Ui, context: &BoardContext<'_>) -> BoardOutput {
        let available = ui.available_size();
        let mut output = BoardOutput::default();
        if !available.x.is_finite()
            || !available.y.is_finite()
            || available.x < 1.0
            || available.y < 1.0
        {
            return output;
        }

        let (canvas_rect, background) = ui.allocate_exact_size(available, Sense::click());
        if canvas_rect.width() < 1.0 || canvas_rect.height() < 1.0 {
            return output;
        }
        output.canvas_rect = canvas_rect;

        let geometry = Geometry::build(context.board, context.now_utc_ms, context.hide_done);

        if self.fit_requested {
            self.fit_requested = false;
            if let Some(bounds) = geometry.layout.bounds() {
                self.camera.fit_to_bounds(world_rect(bounds), canvas_rect);
            } else {
                self.camera.reset_to_origin();
            }
        }

        if let Some(id) = self.reveal.take()
            && let Some(rect) = geometry.screen_rect(&id, &self.camera, canvas_rect)
            && !canvas_rect.shrink(24.0).contains_rect(rect)
        {
            self.camera.pan_screen(canvas_rect.center() - rect.center());
        }

        self.handle_wheel(ui, canvas_rect);
        self.handle_pan(ui, canvas_rect);
        if let Some(targets) = self.pending_due.take() {
            self.open_due_editor(&geometry, &targets, canvas_rect);
        }
        self.handle_keys(ui, context, &geometry, &mut output);
        self.handle_note_input(ui, context, &geometry, canvas_rect, &mut output);
        self.handle_link_input(ui, context, &geometry, canvas_rect, &mut output);

        let painter = ui.painter_at(canvas_rect);
        painter.rect_filled(canvas_rect, 0, theme::CANVAS_BG);
        paint_grid(&painter, &self.camera, canvas_rect);
        let hovered_edge = self.hovered_edge(ui, context, &geometry, canvas_rect);
        if hovered_edge.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        paint_edges(
            &painter,
            context.board,
            &geometry,
            &self.camera,
            canvas_rect,
            &self.selected_edges,
            hovered_edge.as_deref(),
        );
        self.paint_notes(ui, &painter, context, &geometry, canvas_rect, &mut output);
        if let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
            && self.drag.is_none()
            && on_board_layer(ui, pointer)
            && let Some(id) = self.hit_note(&geometry, context, pointer, canvas_rect)
            && self.link_at(&id, pointer).is_some()
        {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        self.paint_link_hint(ui, context, &geometry, canvas_rect);
        self.paint_drop_hint(ui, &geometry, canvas_rect);
        self.paint_marquee(ui, canvas_rect);

        if context.board.notes.is_empty() {
            painter.text(
                canvas_rect.center() + vec2(0.0, -10.0),
                Align2::CENTER_CENTER,
                "Your board is empty",
                FontId::proportional(22.0),
                theme::TEXT_PRIMARY,
            );
            painter.text(
                canvas_rect.center() + vec2(0.0, 20.0),
                Align2::CENTER_CENTER,
                "Type a line in the composer below and press Enter",
                FontId::proportional(13.0),
                theme::TEXT_MUTED,
            );
        }

        self.edge_context_menu(context, &geometry, canvas_rect, &background, &mut output);
        self.show_due_editor(ui, context, &mut output);

        if self.drag.is_some() || self.pan_button.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        output.editing = self.editing.is_some();
        output
    }

    fn handle_wheel(&mut self, ui: &mut Ui, canvas_rect: Rect) {
        let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        if !canvas_rect.contains(pointer) || !on_board_layer(ui, pointer) {
            return;
        }
        let scroll = ui.ctx().input_mut(|input| {
            let delta = input.smooth_scroll_delta;
            input.smooth_scroll_delta = Vec2::ZERO;
            delta
        });
        if scroll.y.abs() < 0.01 {
            return;
        }
        let factor = (scroll.y * 0.0025).exp().clamp(0.5, 2.0);
        self.camera.zoom_at(pointer, canvas_rect, factor);
        ui.ctx().request_repaint();
    }

    fn handle_pan(&mut self, ui: &mut Ui, canvas_rect: Rect) {
        let typing = ui.ctx().memory(|memory| memory.focused().is_some());
        let (
            primary_pressed,
            secondary_pressed,
            middle_pressed,
            primary_down,
            secondary_down,
            middle_down,
            space_down,
            pointer,
            delta,
        ) = ui.input(|input| {
            (
                input.pointer.button_pressed(PointerButton::Primary),
                input.pointer.button_pressed(PointerButton::Secondary),
                input.pointer.button_pressed(PointerButton::Middle),
                input.pointer.primary_down(),
                input.pointer.secondary_down(),
                input.pointer.middle_down(),
                input.key_down(egui::Key::Space),
                input.pointer.latest_pos(),
                input.pointer.delta(),
            )
        });
        let space_pan = space_down && !typing;
        if space_pan && self.pan_button.is_none() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        if self.pan_button.is_none()
            && let Some(pointer) = pointer
            && canvas_rect.contains(pointer)
            && on_board_layer(ui, pointer)
        {
            if primary_pressed && space_pan {
                self.pan_button = Some(PointerButton::Primary);
            } else if secondary_pressed {
                self.pan_button = Some(PointerButton::Secondary);
            } else if middle_pressed {
                self.pan_button = Some(PointerButton::Middle);
            }
        }

        let Some(button) = self.pan_button else {
            return;
        };
        let still_down = match button {
            PointerButton::Primary => primary_down,
            PointerButton::Secondary => secondary_down,
            PointerButton::Middle => middle_down,
            _ => false,
        };
        if !still_down {
            self.pan_button = None;
            return;
        }
        if delta != Vec2::ZERO {
            self.camera.pan_screen(delta);
            ui.ctx().request_repaint();
        }
    }

    fn handle_note_input(
        &mut self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
        output: &mut BoardOutput,
    ) {
        if self.pan_button.is_some() {
            return;
        }
        let pointer = ui.input(|input| input.pointer.interact_pos());
        let primary_down = ui.input(|input| input.pointer.primary_down());
        let primary_released =
            ui.input(|input| input.pointer.button_released(PointerButton::Primary));

        if let Some(drag) = &mut self.drag {
            if primary_down {
                if let Some(pointer) = pointer {
                    let world = self.camera.screen_to_world(pointer, canvas_rect);
                    let world_rect = geometry
                        .world_rect(&drag.id)
                        .unwrap_or_else(|| Rect::from_min_size(world, Vec2::ZERO));
                    if (world - world_rect.min - drag.grab).length() * self.camera.zoom
                        > DRAG_THRESHOLD
                    {
                        drag.moved = true;
                    }
                    if drag.moved {
                        let grab = drag.grab;
                        let dragged = self.dragged_notes(context.board);
                        self.drop_plan =
                            Some(plan_drop(context.board, geometry, &dragged, world, grab));
                    }
                }
            } else {
                let drag = drag.clone();
                if drag.moved {
                    if let Some(pointer) = pointer {
                        let world = self.camera.screen_to_world(pointer, canvas_rect);
                        output.commands.extend(self.commit_note_drop(
                            context.board,
                            geometry,
                            world,
                        ));
                    }
                } else if drag.reselect && primary_released {
                    self.edit_note(context.board, drag.id.clone());
                }
                // A drag that started on the edited note keeps the editor open.
                if let Some(editing) = &self.editing {
                    self.focus_requested = Some(editing.clone());
                }
                self.drag = None;
                self.drop_plan = None;
            }
            ui.ctx().request_repaint();
            return;
        }

        if let Some(marquee) = self.marquee.clone() {
            if primary_down {
                if let Some(pointer) = pointer {
                    let rect = Rect::from_two_pos(marquee.origin, pointer);
                    let mut selection = if marquee.additive {
                        marquee.base.clone()
                    } else {
                        Vec::new()
                    };
                    for id in self.notes_in_rect(geometry, context, rect, canvas_rect) {
                        if !selection.contains(&id) {
                            selection.push(id);
                        }
                    }
                    self.selected = selection;
                }
                ui.ctx().request_repaint();
            } else {
                self.marquee = None;
            }
            return;
        }

        if self.editing.is_some() && self.focus_requested.is_none() && !self.has_editor_focus(ui) {
            self.finish_edit(context.board, true, output);
        }

        let Some(pointer) = pointer else {
            return;
        };
        if !canvas_rect.contains(pointer) || !on_board_layer(ui, pointer) {
            return;
        }
        let (pressed, double, shift) = ui.input(|input| {
            (
                input.pointer.button_pressed(PointerButton::Primary),
                input.pointer.button_double_clicked(PointerButton::Primary),
                input.modifiers.shift,
            )
        });
        if !pressed && !double {
            return;
        }
        // A press inside the open editor belongs to the text field; a press on
        // the rest of the edited note (its margin, checkbox or "!") keeps the
        // editor open and may drag the note.
        let on_editing = self.editing.is_some()
            && self.hit_note(geometry, context, pointer, canvas_rect) == self.editing;
        if on_editing {
            if self.editor_rect.is_none_or(|rect| rect.contains(pointer)) {
                return;
            }
            self.focus_requested = self.editing.clone();
        }
        if double {
            if let Some(id) = self.hit_note(geometry, context, pointer, canvas_rect) {
                self.drag = None;
                self.edit_note(context.board, id);
            }
            return;
        }

        if !on_editing {
            self.finish_edit(context.board, true, output);
            surrender_focus(ui.ctx());
        }

        if let Some(id) = self.add_slot_at(geometry, context, pointer, canvas_rect) {
            output.commands.push(Command::AddNote {
                text: String::new(),
                parent: Some(id),
                container: None,
                at_root: false,
                due: None,
                remind: None,
                important: false,
                source: "human".to_owned(),
            });
            output.edit_new_note = true;
            return;
        }

        if let Some(id) = self.checkbox_at(geometry, context, pointer, canvas_rect) {
            output.commands.extend(toggle_done_commands(
                context.board,
                std::slice::from_ref(&id),
            ));
            return;
        }

        if let Some(id) = self.important_slot_at(geometry, context, pointer, canvas_rect) {
            output.commands.extend(toggle_important_commands(
                context.board,
                std::slice::from_ref(&id),
            ));
            return;
        }

        if let Some(id) = self.link_handle_at(geometry, context, pointer, canvas_rect) {
            self.link = Some(LinkDrag { from: id });
            return;
        }

        if let Some(id) = self.hit_note(geometry, context, pointer, canvas_rect) {
            if !shift && let Some(url) = self.link_at(&id, pointer) {
                output.open = Some(url);
                return;
            }
            if shift {
                self.toggle_note(id);
                return;
            }
            let reselect = self.single_selected() == Some(&id);
            if !self.is_selected(&id) {
                self.select_only(id.clone());
            }
            let world = self.camera.screen_to_world(pointer, canvas_rect);
            let note_rect = geometry
                .world_rect(&id)
                .unwrap_or_else(|| Rect::from_min_size(world, Vec2::ZERO));
            self.drag = Some(NoteDrag {
                id,
                grab: world - note_rect.min,
                moved: false,
                reselect,
            });
            return;
        }

        if let Some(edge) = hit_edge(context.board, geometry, &self.camera, canvas_rect, pointer) {
            if shift {
                self.toggle_edge(edge);
            } else {
                self.selected.clear();
                self.selected_edges = vec![edge];
            }
            return;
        }

        if !shift {
            self.clear_selection();
        }
        self.marquee = Some(Marquee {
            origin: pointer,
            additive: shift,
            base: self.selected.clone(),
        });
    }

    /// Visible notes whose screen rect lies fully inside the box.
    fn notes_in_rect(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        rect: Rect,
        canvas_rect: Rect,
    ) -> Vec<NoteId> {
        if rect.width() < DRAG_THRESHOLD && rect.height() < DRAG_THRESHOLD {
            return Vec::new();
        }
        context
            .board
            .notes
            .iter()
            .filter(|note| {
                geometry
                    .screen_rect(&note.id, &self.camera, canvas_rect)
                    .is_some_and(|screen| rect.contains_rect(screen))
            })
            .map(|note| note.id.clone())
            .collect()
    }

    /// The note whose done checkbox is under the pointer.
    fn checkbox_at(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        pointer: Pos2,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        let id = self.hit_note(geometry, context, pointer, canvas_rect)?;
        if context.board.note(&id).is_some_and(|note| note.inbox) {
            return None;
        }
        let screen = geometry.screen_rect(&id, &self.camera, canvas_rect)?;
        let header = header_rect(screen, self.camera.zoom);
        checkbox_rect(header, self.camera.zoom)
            .expand(2.0)
            .contains(pointer)
            .then_some(id)
    }

    /// The note whose "!" slot is under the pointer.
    fn important_slot_at(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        pointer: Pos2,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        let id = self.hit_note(geometry, context, pointer, canvas_rect)?;
        if context.board.note(&id).is_some_and(|note| note.inbox) {
            return None;
        }
        let screen = geometry.screen_rect(&id, &self.camera, canvas_rect)?;
        important_rect(header_rect(screen, self.camera.zoom), self.camera.zoom)
            .expand(2.0)
            .contains(pointer)
            .then_some(id)
    }

    /// The URL of the link under a screen point in a painted note's text.
    fn link_at(&self, id: &str, pointer: Pos2) -> Option<String> {
        let (galley, origin) = self.body_galleys.get(id)?;
        let local = pointer - *origin;
        if !galley.rect.expand(1.0).contains(local.to_pos2()) {
            return None;
        }
        let cursor = galley.cursor_from_pos(local);
        // The cursor sits between characters; the glyph under the pointer is
        // the one whose box holds it, so check the characters on both sides.
        let text = galley.text();
        let links = find_links(text);
        [cursor.index.saturating_sub(1), cursor.index]
            .into_iter()
            .filter_map(|char_index| {
                let byte = text.char_indices().nth(char_index.into())?.0;
                let glyph = galley.pos_from_cursor(egui::text::CCursor::new(char_index));
                let next = galley.pos_from_cursor(egui::text::CCursor::new(char_index + 1));
                let glyph_box = Rect::from_min_max(glyph.min, pos2(next.min.x, glyph.max.y));
                (glyph_box.contains(local.to_pos2()) || glyph_box.width() <= 0.0).then_some(byte)
            })
            .find_map(|byte| {
                links
                    .iter()
                    .find(|link| link.range.contains(&byte))
                    .map(|link| link.url.clone())
            })
    }

    /// The decoded thumbnail for an image attachment, loaded on first use.
    fn thumbnail(
        &mut self,
        ctx: &egui::Context,
        context: &BoardContext<'_>,
        attachment: &crate::attach::Attachment,
    ) -> Option<egui::TextureHandle> {
        self.thumbnails
            .entry(attachment.file.clone())
            .or_insert_with(|| {
                let path = crate::attach::stored_path(context.attachments_dir, attachment);
                load_thumbnail(ctx, &path, &attachment.file)
            })
            .clone()
    }

    /// The container whose "+" slot is under the pointer.
    fn add_slot_at(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        pointer: Pos2,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        let id = self.hit_note(geometry, context, pointer, canvas_rect)?;
        if !geometry.is_container(&id) {
            return None;
        }
        let inbox = context.board.note(&id).is_some_and(|note| note.inbox);
        let screen = geometry.screen_rect(&id, &self.camera, canvas_rect)?;
        add_rect(
            header_rect(screen, self.camera.zoom),
            self.camera.zoom,
            inbox,
        )
        .expand(2.0)
        .contains(pointer)
        .then_some(id)
    }

    /// The note whose link handle is under the pointer. Handles show on the
    /// hovered note and on a single selected note; the smallest note wins.
    fn link_handle_at(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        pointer: Pos2,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        let mut best: Option<(f32, NoteId)> = None;
        for note in &context.board.notes {
            if self.editing.as_ref() == Some(&note.id) {
                continue;
            }
            let Some(screen) = geometry.screen_rect(&note.id, &self.camera, canvas_rect) else {
                continue;
            };
            if (pointer - link_handle_center(screen)).length() > LINK_HANDLE_RADIUS * 1.5 {
                continue;
            }
            let area = screen.width() * screen.height();
            if best.as_ref().is_none_or(|(best, _)| area < *best) {
                best = Some((area, note.id.clone()));
            }
        }
        best.map(|(_, id)| id)
    }

    /// The note whose link handle should be drawn: the one under the handle,
    /// else the innermost note under the pointer.
    fn handle_owner(
        &self,
        ui: &Ui,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        if self.drag.is_some() || self.link.is_some() || self.marquee.is_some() {
            return None;
        }
        let pointer = ui.input(|input| input.pointer.hover_pos())?;
        if !on_board_layer(ui, pointer) {
            return None;
        }
        self.link_handle_at(geometry, context, pointer, canvas_rect)
            .or_else(|| self.hit_note(geometry, context, pointer, canvas_rect))
    }

    /// The arrow under the pointer, when no note is.
    fn hovered_edge(
        &self,
        ui: &Ui,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
    ) -> Option<EdgeId> {
        if self.drag.is_some() || self.link.is_some() || self.marquee.is_some() {
            return None;
        }
        let pointer = ui.input(|input| input.pointer.hover_pos())?;
        if !canvas_rect.contains(pointer)
            || !on_board_layer(ui, pointer)
            || self
                .hit_note(geometry, context, pointer, canvas_rect)
                .is_some()
        {
            return None;
        }
        hit_edge(context.board, geometry, &self.camera, canvas_rect, pointer)
    }

    /// Right-click on an arrow opens a small menu for it.
    fn edge_context_menu(
        &mut self,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
        background: &egui::Response,
        output: &mut BoardOutput,
    ) {
        if background.secondary_clicked()
            && let Some(pointer) = background.interact_pointer_pos()
            && self
                .hit_note(geometry, context, pointer, canvas_rect)
                .is_none()
        {
            self.edge_menu = hit_edge(context.board, geometry, &self.camera, canvas_rect, pointer);
            if let Some(edge) = &self.edge_menu {
                self.selected.clear();
                self.selected_edges = vec![edge.clone()];
            }
        }
        let Some(edge) = self.edge_menu.clone() else {
            return;
        };
        let mut delete = false;
        let shown = background.context_menu(|ui| {
            if ui
                .button(RichText::new("Delete link").color(theme::SAVE_ERROR))
                .on_hover_text("Delete or Backspace")
                .clicked()
            {
                delete = true;
                ui.close();
            }
        });
        if delete && context.board.edge(&edge).is_some() {
            output.commands.push(Command::Unlink { edge_id: edge });
            self.selected_edges.clear();
            self.edge_menu = None;
        } else if shown.is_none() {
            self.edge_menu = None;
        }
    }

    fn has_editor_focus(&self, ui: &Ui) -> bool {
        ui.memory(|memory| memory.focused().is_some())
    }

    fn finish_edit(&mut self, board: &Board, keep: bool, output: &mut BoardOutput) {
        let Some(id) = self.editing.take() else {
            return;
        };
        let buffer = std::mem::take(&mut self.edit_buffer);
        if keep
            && let Some(note) = board.note(&id)
            && note.text != buffer
        {
            output.commands.push(Command::SetText { id, text: buffer });
        }
    }

    fn handle_link_input(
        &mut self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
        output: &mut BoardOutput,
    ) {
        let Some(from) = self.link.clone() else {
            return;
        };
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return;
        };
        if ui.input(|input| input.pointer.primary_down()) {
            ui.ctx().request_repaint();
            return;
        }
        if let Some(target) = self.hit_note(geometry, context, pointer, canvas_rect)
            && target != from.from
        {
            output.commands.push(Command::Link {
                from: from.from,
                to: target,
                kind: None,
            });
        }
        self.link = None;
    }

    /// Board keys. They act only when no text field has keyboard focus, except
    /// Escape, which also closes the inline editor.
    fn handle_keys(
        &mut self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        output: &mut BoardOutput,
    ) {
        let ctx = ui.ctx().clone();
        let focused = ctx.memory(|memory| memory.focused());
        let editor_focused = self.editing.is_some()
            && focused.is_some_and(|focused| Some(focused) == self.editor_id(ui));

        if self.editing.is_some()
            && (editor_focused || focused.is_none())
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.finish_edit(context.board, true, output);
            surrender_focus(&ctx);
            return;
        }
        if focused.is_some() || self.editing.is_some() {
            return;
        }

        let shift_ctrl = Modifiers::COMMAND | Modifiers::SHIFT;
        let (ungroup, group, important, due) = ctx.input_mut(|input| {
            (
                input.consume_key(shift_ctrl, Key::G),
                input.consume_key(Modifiers::COMMAND, Key::G),
                input.consume_key(Modifiers::COMMAND, Key::I),
                input.consume_key(Modifiers::COMMAND, Key::D),
            )
        });
        if due {
            let targets = self.selected.clone();
            self.open_due_editor(geometry, &targets, ui.max_rect());
        }
        if group {
            self.group_selection(context.board, output);
        }
        if ungroup {
            output
                .commands
                .extend(ungroup_commands(context.board, &self.selected));
        }
        if important {
            output
                .commands
                .extend(toggle_important_commands(context.board, &self.selected));
        }
        let (escape, delete, enter, select_all, toggle_done, close) = ctx.input_mut(|input| {
            let escape = !self.selected.is_empty() || !self.selected_edges.is_empty();
            let escape = escape && input.consume_key(Modifiers::NONE, Key::Escape);
            let delete = input.consume_key(Modifiers::NONE, Key::Delete)
                | input.consume_key(Modifiers::NONE, Key::Backspace);
            let close = input.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
            let toggle_done = input.consume_key(Modifiers::COMMAND, Key::Enter);
            let enter = input.consume_key(Modifiers::NONE, Key::Enter);
            let select_all = input.consume_key(Modifiers::COMMAND, Key::A);
            (escape, delete, enter, select_all, toggle_done, close)
        });

        if escape {
            self.clear_selection();
        }
        if delete {
            let (commands, notes) = self.delete_selection(context.board);
            output.deleted_notes += notes;
            output.commands.extend(commands);
            ctx.request_repaint();
        }
        if enter && let Some(id) = self.single_selected().cloned() {
            self.edit_note(context.board, id);
        }
        // Typing with one note selected opens its editor and appends the text.
        // Whitespace alone does not count: Space is held to pan.
        if let Some(id) = self.single_selected().cloned() {
            let typed: String = ctx.input_mut(|input| {
                let typed: String = input
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if typed.trim().is_empty() {
                    return String::new();
                }
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Text(_)));
                typed
            });
            if !typed.is_empty() {
                self.edit_note(context.board, id);
                self.edit_buffer.push_str(&typed);
            }
        }
        if toggle_done {
            output
                .commands
                .extend(toggle_done_commands(context.board, &self.selected));
        }
        if close {
            output
                .commands
                .extend(close_commands(context.board, &self.selected));
        }
        if select_all {
            self.selected = context
                .board
                .notes
                .iter()
                .filter(|note| geometry.world_rect(&note.id).is_some())
                .map(|note| note.id.clone())
                .collect();
            self.selected_edges.clear();
        }
    }

    /// Ctrl+G: wrap the selection (minus the Inbox and descendants of other
    /// selected notes) in a new container and open its title for editing.
    fn group_selection(&mut self, board: &Board, output: &mut BoardOutput) {
        let ids: Vec<NoteId> = self
            .selected
            .iter()
            .filter(|id| board.note(id).is_some_and(|note| !note.inbox))
            .filter(|id| {
                !self
                    .selected
                    .iter()
                    .any(|other| other != *id && is_ancestor_or_self(board, other, id))
            })
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        output.commands.push(Command::Wrap {
            ids,
            text: String::new(),
        });
        output.edit_new_note = true;
    }

    /// Open the due-date popover for `targets` under the first one.
    fn open_due_editor(&mut self, geometry: &Geometry, targets: &[NoteId], canvas_rect: Rect) {
        if targets.is_empty() {
            return;
        }
        let anchor = geometry
            .screen_rect(&targets[0], &self.camera, canvas_rect)
            .map_or(canvas_rect.center() - vec2(140.0, 60.0), |rect| {
                rect.left_bottom() + vec2(0.0, 6.0)
            });
        self.due_editor = Some(DueEditor {
            targets: targets.to_vec(),
            text: String::new(),
            anchor,
            focus: true,
            calendar: None,
        });
    }

    fn show_due_editor(
        &mut self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        output: &mut BoardOutput,
    ) {
        let Some(mut editor) = self.due_editor.take() else {
            return;
        };
        let ctx = ui.ctx().clone();
        let field_id = egui::Id::unique("rustboard.due_editor.field");
        let field_focused = ctx.memory(|memory| memory.has_focus(field_id));
        let escape =
            field_focused && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        let enter =
            field_focused && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
        if escape {
            surrender_focus(&ctx);
            return;
        }
        let parsed = crate::capture::parse_due_phrase(&editor.text, context.now_utc_ms, context.tz);
        let mut chosen: Option<Option<TimeSpec>> = None;
        if enter && parsed.is_some() {
            chosen = Some(parsed.clone());
        }
        let any_due = editor.targets.iter().any(|id| {
            context
                .board
                .note(id)
                .is_some_and(|note| note.due.is_some())
        });
        let first_due = editor
            .targets
            .first()
            .and_then(|id| context.board.note(id))
            .and_then(|note| note.due.clone());
        let today = jiff::tz::TimeZone::get(context.tz)
            .ok()
            .zip(jiff::Timestamp::from_millisecond(context.now_utc_ms).ok())
            .map_or_else(
                || jiff::civil::date(2026, 1, 1),
                |(zone, now)| zone.to_datetime(now).date(),
            );
        let selected_day = first_due
            .as_ref()
            .and_then(|due| due.local.parse::<jiff::civil::DateTime>().ok())
            .map(|civil| civil.date());
        let calendar = editor
            .calendar
            .get_or_insert_with(|| super::calendar::CalendarState::new(today, first_due.as_ref()));
        let mut close = false;
        let area = egui::Area::new(egui::Id::unique("rustboard.due_editor"))
            .order(egui::Order::Foreground)
            .fixed_pos(editor.anchor)
            .constrain(true)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(280.0);
                    let count = editor.targets.len();
                    ui.label(
                        RichText::new(if count == 1 {
                            "Due date".to_owned()
                        } else {
                            format!("Due date for {count} notes")
                        })
                        .strong(),
                    );
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut editor.text)
                            .id(field_id)
                            .hint_text("fri 4pm, tomorrow, in 2h, 12/1 9:30")
                            .desired_width(f32::INFINITY),
                    );
                    if editor.focus {
                        response.request_focus();
                        editor.focus = false;
                    }
                    let preview = match (&parsed, editor.text.trim().is_empty()) {
                        (Some(spec), _) => due_label(spec, context.now_utc_ms).map_or_else(
                            || spec.local.replace('T', " "),
                            |(label, _)| {
                                let exact = spec
                                    .local
                                    .parse::<jiff::civil::DateTime>()
                                    .map(|civil| civil.strftime("%a %Y-%m-%d %H:%M").to_string())
                                    .unwrap_or_else(|_| spec.local.replace('T', " "));
                                format!("{label}  ({exact})")
                            },
                        ),
                        (None, true) => "Type a date or pick one below".to_owned(),
                        (None, false) => "Not understood yet".to_owned(),
                    };
                    ui.label(RichText::new(preview).size(12.0).color(theme::TEXT_MUTED));
                    ui.horizontal_wrapped(|ui| {
                        for (label, phrase) in [
                            ("Today", "eod"),
                            ("Tomorrow", "tomorrow"),
                            ("Next week", "next week"),
                            ("Weekend", "weekend"),
                        ] {
                            if ui.button(label).clicked() {
                                chosen = Some(crate::capture::parse_due_phrase(
                                    phrase,
                                    context.now_utc_ms,
                                    context.tz,
                                ));
                            }
                        }
                        if any_due
                            && ui
                                .button(RichText::new("Clear").color(theme::SAVE_ERROR))
                                .clicked()
                        {
                            chosen = Some(None);
                        }
                    });
                    ui.separator();
                    if let Some(due) =
                        super::calendar::show(ui, calendar, today, selected_day, context.tz)
                    {
                        chosen = Some(Some(due));
                    }
                    ui.label(
                        RichText::new(
                            "Enter sets · Esc closes · the reminder follows the due date",
                        )
                        .size(10.5)
                        .color(theme::TEXT_MUTED),
                    );
                });
            });
        if let Some(due) = chosen {
            output
                .commands
                .extend(editor.targets.iter().filter_map(|id| {
                    context.board.note(id).map(|_| Command::SetDue {
                        id: id.clone(),
                        due: due.clone(),
                    })
                }));
            close = true;
        }
        // A click outside the popover closes it.
        let clicked_outside = ctx.input(|input| input.pointer.any_pressed())
            && ctx
                .input(|input| input.pointer.interact_pos())
                .is_some_and(|pointer| !area.response.rect.contains(pointer));
        if close || (clicked_outside && !editor.focus) {
            surrender_focus(&ctx);
            return;
        }
        self.due_editor = Some(editor);
    }

    fn editor_id(&self, ui: &Ui) -> Option<egui::Id> {
        self.editing
            .as_ref()
            .map(|id| ui.scope_id().with(("board_editor", id.clone())))
    }

    /// Commands that delete the selection: arrows first, then each selected
    /// note whose ancestors are not also selected (the subtree goes with it).
    /// Returns the commands and the number of notes asked for.
    fn delete_selection(&mut self, board: &Board) -> (Vec<Command>, usize) {
        let mut commands: Vec<Command> = self
            .selected_edges
            .iter()
            .filter(|id| board.edge(id).is_some())
            .map(|id| Command::Unlink {
                edge_id: id.clone(),
            })
            .collect();
        let roots: Vec<NoteId> = self
            .selected
            .iter()
            .filter(|id| board.note(id).is_some_and(|note| !note.inbox))
            .filter(|id| {
                !self
                    .selected
                    .iter()
                    .any(|other| other != *id && is_ancestor_or_self(board, other, id))
            })
            .cloned()
            .collect();
        let notes = roots.len();
        commands.extend(roots.into_iter().map(|id| Command::Delete { id }));
        self.clear_selection();
        (commands, notes)
    }

    /// The innermost visible note under the pointer.
    fn hit_note(
        &self,
        geometry: &Geometry,
        context: &BoardContext<'_>,
        pointer: Pos2,
        canvas_rect: Rect,
    ) -> Option<NoteId> {
        let mut best: Option<(f32, NoteId)> = None;
        for note in &context.board.notes {
            if let Some(rect) = geometry.screen_rect(&note.id, &self.camera, canvas_rect)
                && rect.contains(pointer)
            {
                let area = rect.width() * rect.height();
                if best.as_ref().is_none_or(|(best, _)| area < *best) {
                    best = Some((area, note.id.clone()));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    /// The notes a drag moves: the whole selection when the pressed note is
    /// part of it, otherwise just that note. Descendants of other moved notes
    /// are dropped because they travel with their ancestor.
    fn dragged_notes(&self, board: &Board) -> Vec<NoteId> {
        let Some(drag) = &self.drag else {
            return Vec::new();
        };
        let mut ids = if self.is_selected(&drag.id) {
            let mut ids = vec![drag.id.clone()];
            ids.extend(self.selected.iter().filter(|id| **id != drag.id).cloned());
            ids
        } else {
            vec![drag.id.clone()]
        };
        ids.retain(|id| board.note(id).is_some());
        let all = ids.clone();
        ids.retain(|id| {
            !all.iter()
                .any(|other| other != id && is_ancestor_or_self(board, other, id))
        });
        ids
    }

    /// Commit a note drag at the given world position. Used by the release
    /// handler and by the interaction tests.
    fn commit_note_drop(
        &mut self,
        board: &Board,
        geometry: &Geometry,
        drop_world: Pos2,
    ) -> Vec<Command> {
        let Some(drag) = self.drag.clone() else {
            return Vec::new();
        };
        let dragged = self.dragged_notes(board);
        let plan = plan_drop(board, geometry, &dragged, drop_world, drag.grab);
        drop_commands(board, geometry, &dragged, &plan)
    }

    fn paint_notes(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
        output: &mut BoardOutput,
    ) {
        let handle_owner = self.handle_owner(ui, geometry, context, canvas_rect);
        self.editor_rect = None;
        self.body_galleys.clear();
        for note in paint_order(context.board, geometry) {
            let Some(screen) = geometry.screen_rect(&note.id, &self.camera, canvas_rect) else {
                continue;
            };
            if !canvas_rect.intersects(screen) {
                continue;
            }
            let opacity = opacity_for(note, context.now_utc_ms);
            let palette = theme::note_palette(note.color.clamp(0, 255) as u8);
            let selected = self.is_selected(&note.id);
            let container = geometry.is_container(&note.id);
            let header = header_rect(screen, self.camera.zoom);
            let done = note.status == Status::Done;

            paint_card(
                painter,
                screen,
                theme::CARD_CORNER,
                palette,
                selected,
                opacity,
            );

            // Far out, a card is a dot: draw just the card, no controls.
            if screen.width() < MIN_DETAILED_CARD || screen.height() < MIN_DETAILED_CARD * 0.6 {
                continue;
            }
            let label_font =
                (theme::NOTE_TEXT_SIZE * self.camera.zoom * 0.9).clamp(4.0, MAX_SCREEN_FONT);
            let text_color = if done {
                dim(palette.ink, opacity * 0.45)
            } else {
                dim(palette.ink, opacity)
            };
            let padding = (theme::NOTE_PADDING * self.camera.zoom).max(2.0);
            let checkbox = checkbox_rect(header, self.camera.zoom);
            let title_left = if note.inbox {
                screen.left() + padding
            } else {
                paint_checkbox(painter, checkbox, done, note.closed, palette.ink, opacity);
                checkbox.right() + padding * 0.75
            };
            let bang = important_rect(header, self.camera.zoom);
            let bang_hovered = ui
                .input(|input| input.pointer.hover_pos())
                .is_some_and(|pointer| bang.expand(2.0).contains(pointer));
            if !note.inbox && (note.important || bang_hovered) {
                let color = if note.important {
                    dim(theme::IMPORTANT, opacity)
                } else {
                    dim(theme::IMPORTANT, opacity * 0.35)
                };
                painter.text(
                    bang.center(),
                    Align2::CENTER_CENTER,
                    "!",
                    FontId::proportional((label_font * 1.25).max(4.0)),
                    color,
                );
            }
            if bang_hovered && !note.inbox {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }

            let editing = self.editing.as_deref() == Some(note.id.as_str());
            let (body, max_text) = if container {
                let add = add_rect(header, self.camera.zoom, note.inbox);
                let add_hovered = ui
                    .input(|input| input.pointer.hover_pos())
                    .is_some_and(|pointer| add.expand(2.0).contains(pointer));
                let add_alpha = if add_hovered { 0.9 } else { 0.4 };
                painter.text(
                    add.center(),
                    Align2::CENTER_CENTER,
                    "+",
                    FontId::proportional((label_font * 1.35).max(4.0)),
                    dim(palette.ink, opacity * add_alpha),
                );
                if add_hovered {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let progress_width = match child_progress(context.board, &note.id) {
                    Some((closed, total)) => {
                        let galley = painter.layout_no_wrap(
                            format!("{closed}/{total}"),
                            FontId::proportional(label_font * 0.85),
                            dim(palette.ink, opacity * 0.6),
                        );
                        let width = galley.size().x;
                        painter.galley(
                            pos2(
                                add.left() - padding * 0.5 - width,
                                header.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            Color32::TRANSPARENT,
                        );
                        width + padding
                    }
                    None => 0.0,
                };
                let inset = 2.0 * self.camera.zoom;
                let right = (add.left() - padding * 0.5 - progress_width).max(title_left);
                let band = Rect::from_min_max(
                    pos2(title_left, header.top() + inset),
                    pos2(right, (header.bottom() - inset).max(header.top() + inset)),
                );
                (band, CONTAINER_TEXT_MAX)
            } else {
                let chip = paint_due_chip(
                    painter,
                    screen,
                    note,
                    self.camera.zoom,
                    opacity,
                    context.now_utc_ms,
                );
                let snoozed = is_snoozed(note, context.now_utc_ms);
                if snoozed {
                    paint_snooze_mark(painter, screen, self.camera.zoom, opacity);
                }
                let attach_chip =
                    paint_attachment_chip(painter, screen, note, self.camera.zoom, opacity);
                let mut rect = leaf_body_rect(screen, checkbox, chip, snoozed, self.camera.zoom);
                if let Some(attach_chip) = attach_chip
                    && chip.is_none()
                {
                    rect.max.y = rect.max.y.min(attach_chip.top() - 2.0 * self.camera.zoom);
                    rect.max.y = rect.max.y.max(rect.min.y);
                }
                let images: Vec<crate::attach::Attachment> = note
                    .attachments
                    .iter()
                    .filter(|attachment| attachment.is_image())
                    .cloned()
                    .collect();
                let textures: Vec<egui::TextureHandle> = images
                    .iter()
                    .filter_map(|attachment| self.thumbnail(ui.ctx(), context, attachment))
                    .collect();
                if !textures.is_empty() {
                    let has_text = !note.text.trim().is_empty() || editing;
                    let (image_area, text_area) = split_for_image(rect, has_text);
                    let gap = 4.0 * self.camera.zoom;
                    for (texture, cell) in
                        textures
                            .iter()
                            .zip(gallery_cells(image_area, textures.len(), gap))
                    {
                        let size = texture.size_vec2();
                        let scale = (cell.width() / size.x).min(cell.height() / size.y);
                        let image_rect = Rect::from_center_size(cell.center(), size * scale);
                        painter.image(
                            texture.id(),
                            image_rect,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE.gamma_multiply(opacity),
                        );
                    }
                    rect = text_area;
                }
                (rect, BODY_TEXT_MAX)
            };
            if !editing
                && let Some(laid_out) = paint_body_text(
                    painter,
                    body,
                    &note.text,
                    max_text,
                    self.camera.zoom,
                    text_color,
                    // Closed notes are dimmed but not struck through.
                    done && !note.closed,
                    canvas_rect,
                )
            {
                self.body_galleys.insert(note.id.clone(), laid_out);
            }

            // The card's context menu registers before the editor so the text
            // field stays on top for clicks and selection.
            let card_id = ui.scope_id().with(("note_card", note.id.clone()));
            let response = ui.interact(screen, card_id, Sense::click());
            if response.secondary_clicked() && !self.is_selected(&note.id) {
                self.select_only(note.id.clone());
            }
            let targets: Vec<NoteId> = if self.is_selected(&note.id) {
                self.selected.clone()
            } else {
                vec![note.id.clone()]
            };
            response.context_menu(|ui| {
                self.context_menu(ui, context, note, &targets, output);
            });

            if editing {
                let editor_rect = body;
                self.editor_rect = Some(editor_rect);
                let over_margin = ui
                    .input(|input| input.pointer.hover_pos())
                    .is_some_and(|pointer| screen.contains(pointer) && !body.contains(pointer));
                if over_margin && self.drag.is_none() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
                if editor_rect.width() > 8.0 && editor_rect.height() > 8.0 {
                    let editor_id = ui.scope_id().with(("board_editor", note.id.clone()));
                    let world_size = fit_world_size(
                        painter,
                        &self.edit_buffer,
                        editor_rect,
                        max_text,
                        self.camera.zoom,
                    );
                    let font_size = (world_size * self.camera.zoom).clamp(0.01, MAX_SCREEN_FONT);
                    let mut layouter = body_layouter(world_size, self.camera.zoom, palette.ink);
                    let editor =
                        body_editor(&mut self.edit_buffer, editor_rect, font_size, &mut layouter)
                            .id(editor_id);
                    // egui's default caret is light blue, invisible on a
                    // sticky: draw it in the note's ink instead.
                    let default_caret = ui.visuals().text_cursor.stroke;
                    ui.visuals_mut().text_cursor.stroke =
                        Stroke::new((font_size * 0.08).clamp(1.5, 3.0), palette.ink);
                    let response = ui.put(editor_rect, editor);
                    ui.visuals_mut().text_cursor.stroke = default_caret;
                    if self.focus_requested.as_deref() == Some(note.id.as_str()) {
                        response.request_focus();
                        self.focus_requested = None;
                    }
                    if response.has_focus() {
                        ui.ctx().request_repaint();
                    }
                }
            } else if self.single_selected().map(String::as_str) == Some(note.id.as_str())
                || handle_owner.as_deref() == Some(note.id.as_str())
            {
                let center = link_handle_center(screen);
                painter.circle_filled(center, LINK_HANDLE_RADIUS, dim(theme::ACCENT, opacity));
                let hovered = ui
                    .input(|input| input.pointer.hover_pos())
                    .is_some_and(|pointer| (pointer - center).length() <= LINK_HANDLE_RADIUS * 1.5);
                if hovered {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
            }
        }
    }

    fn context_menu(
        &mut self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        note: &Note,
        targets: &[NoteId],
        output: &mut BoardOutput,
    ) {
        let many = targets.len() > 1;
        if !many && ui.button("Edit").clicked() {
            self.edit_note(context.board, note.id.clone());
            ui.close();
        }
        let protected = targets
            .iter()
            .all(|id| context.board.note(id).is_some_and(|note| note.inbox));
        let all_done = targets.iter().all(|id| {
            context
                .board
                .note(id)
                .is_some_and(|note| note.status == Status::Done)
        });
        let label = match (all_done, many) {
            (true, _) => "Reopen",
            (false, true) => "Mark all done",
            (false, false) => "Mark done",
        };
        if !protected && ui.button(label).on_hover_text("Ctrl+Enter").clicked() {
            output
                .commands
                .extend(toggle_done_commands(context.board, targets));
            ui.close();
        }
        let close = close_commands(context.board, targets);
        if !protected
            && !close.is_empty()
            && ui
                .button("Close (won't do)")
                .on_hover_text("Finish without doing it (Ctrl+Shift+Enter)")
                .clicked()
        {
            output.commands.extend(close);
            ui.close();
        }
        if !protected {
            let all_important = targets
                .iter()
                .all(|id| context.board.note(id).is_some_and(|note| note.important));
            let label = if all_important {
                "Not important"
            } else {
                "Mark important"
            };
            if ui.button(label).on_hover_text("Ctrl+I").clicked() {
                output
                    .commands
                    .extend(toggle_important_commands(context.board, targets));
                ui.close();
            }
        }
        if !protected && ui.button("Due date…").on_hover_text("Ctrl+D").clicked() {
            self.pending_due = Some(targets.to_vec());
            ui.close();
        }
        if !many
            && ui
                .button("Attach file…")
                .on_hover_text("Or drop files on the note")
                .clicked()
        {
            output.pick_files_for = Some(note.id.clone());
            ui.close();
        }
        if !many && !note.attachments.is_empty() {
            ui.menu_button(format!("Attachments ({})", note.attachments.len()), |ui| {
                for attachment in &note.attachments {
                    ui.horizontal(|ui| {
                        let label = format!(
                            "{}  ({})",
                            attachment.name,
                            crate::attach::size_label(attachment.size)
                        );
                        if ui.button(label).on_hover_text("Open").clicked() {
                            let path =
                                crate::attach::stored_path(context.attachments_dir, attachment);
                            output.open = Some(path.display().to_string());
                            ui.close();
                        }
                        if ui
                            .small_button(RichText::new("Remove").color(theme::SAVE_ERROR))
                            .clicked()
                        {
                            output.commands.push(Command::Detach {
                                id: note.id.clone(),
                                file: attachment.file.clone(),
                            });
                            ui.close();
                        }
                    });
                }
            });
        }
        if ui.button("Snooze 1 hour").clicked() {
            if let Some(until) = snooze_after(context.now_utc_ms, 60, context.tz) {
                output
                    .commands
                    .extend(targets.iter().map(|id| Command::Snooze {
                        id: id.clone(),
                        until: until.clone(),
                    }));
            }
            ui.close();
        }
        if ui.button("Snooze until tomorrow 09:00").clicked() {
            if let Some(until) = snooze_tomorrow(context.now_utc_ms, context.tz) {
                output
                    .commands
                    .extend(targets.iter().map(|id| Command::Snooze {
                        id: id.clone(),
                        until: until.clone(),
                    }));
            }
            ui.close();
        }
        let snoozed: Vec<NoteId> = targets
            .iter()
            .filter(|id| {
                context
                    .board
                    .note(id)
                    .is_some_and(|note| note.snooze.is_some())
            })
            .cloned()
            .collect();
        if !snoozed.is_empty() && ui.button("Unsnooze").clicked() {
            output
                .commands
                .extend(snoozed.into_iter().map(|id| Command::Unsnooze { id }));
            ui.close();
        }
        ui.separator();
        let pinned: Vec<NoteId> = targets
            .iter()
            .filter(|id| {
                context
                    .board
                    .note(id)
                    .is_some_and(|note| note.layout == crate::model::LayoutMode::Pinned)
            })
            .cloned()
            .collect();
        if !pinned.is_empty() && ui.button("Unpin (back to the row)").clicked() {
            output
                .commands
                .extend(pinned.into_iter().map(|id| Command::Unpin { id }));
            ui.close();
        }
        if !protected
            && ui
                .button("Group into a container")
                .on_hover_text("Ctrl+G")
                .clicked()
        {
            self.selected = targets.to_vec();
            self.group_selection(context.board, output);
            ui.close();
        }
        let has_children = targets.iter().any(|id| {
            context.board.has_children(id) && !context.board.note(id).is_some_and(|n| n.inbox)
        });
        if has_children && ui.button("Ungroup").on_hover_text("Ctrl+Shift+G").clicked() {
            output
                .commands
                .extend(ungroup_commands(context.board, targets));
            ui.close();
        }
        if protected {
            return;
        }
        ui.separator();
        let label = if many {
            format!("Delete {} notes", targets.len())
        } else {
            "Delete".to_owned()
        };
        if ui
            .button(RichText::new(label).color(theme::SAVE_ERROR))
            .on_hover_text("Delete or Backspace")
            .clicked()
        {
            self.selected = targets.to_vec();
            self.selected_edges.clear();
            let (commands, notes) = self.delete_selection(context.board);
            output.deleted_notes += notes;
            output.commands.extend(commands);
            ui.close();
        }
    }

    fn paint_marquee(&self, ui: &mut Ui, canvas_rect: Rect) {
        let Some(marquee) = &self.marquee else {
            return;
        };
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return;
        };
        let rect = Rect::from_two_pos(marquee.origin, pointer);
        let painter = ui.painter_at(canvas_rect);
        painter.rect_filled(rect, 2, theme::ACCENT.gamma_multiply(0.12));
        painter.rect_stroke(rect, 2, Stroke::new(1.0, theme::ACCENT), StrokeKind::Inside);
    }

    fn paint_drop_hint(&self, ui: &mut Ui, geometry: &Geometry, canvas_rect: Rect) {
        let Some(drag) = &self.drag else {
            return;
        };
        if !drag.moved {
            return;
        }
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return;
        };
        let painter = ui.painter_at(canvas_rect);
        match &self.drop_plan {
            Some(DropPlan::Nest { target }) => {
                if let Some(rect) = geometry.screen_rect(target, &self.camera, canvas_rect) {
                    painter.rect_stroke(
                        rect.expand(3.0),
                        theme::CARD_CORNER,
                        Stroke::new(2.0, theme::ACCENT),
                        StrokeKind::Outside,
                    );
                }
            }
            Some(DropPlan::Place { marker, after, .. }) => {
                if let Some(rect) = geometry.screen_rect(marker, &self.camera, canvas_rect) {
                    let x = if *after {
                        rect.right() + 4.0
                    } else {
                        rect.left() - 4.0
                    };
                    painter.vline(x, rect.y_range(), Stroke::new(3.0, theme::ACCENT));
                }
            }
            Some(DropPlan::Pin { .. }) | None => {}
        }
        if let Some(source) = geometry.screen_rect(&drag.id, &self.camera, canvas_rect) {
            let grab = drag.grab * self.camera.zoom;
            painter.rect_stroke(
                Rect::from_min_size(pointer - grab, source.size()),
                theme::CARD_CORNER,
                Stroke::new(1.0, theme::ACCENT),
                StrokeKind::Outside,
            );
        }
    }

    /// While linking, draw a live arrow from the source to the pointer and
    /// outline the note it would link to.
    fn paint_link_hint(
        &self,
        ui: &mut Ui,
        context: &BoardContext<'_>,
        geometry: &Geometry,
        canvas_rect: Rect,
    ) {
        let Some(link) = &self.link else {
            return;
        };
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        ui.ctx().request_repaint();
        let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        let Some(source) = geometry.screen_rect(&link.from, &self.camera, canvas_rect) else {
            return;
        };
        let painter = ui.painter_at(canvas_rect);
        let target = self
            .hit_note(geometry, context, pointer, canvas_rect)
            .filter(|target| *target != link.from);
        let end = match target
            .as_ref()
            .and_then(|target| geometry.screen_rect(target, &self.camera, canvas_rect))
        {
            Some(rect) => {
                painter.rect_stroke(
                    rect.expand(3.0),
                    theme::CARD_CORNER,
                    Stroke::new(2.0, theme::ACCENT),
                    StrokeKind::Outside,
                );
                border_point(rect, link_handle_center(source))
            }
            None => pointer,
        };
        let start = link_handle_center(source);
        painter.line_segment([start, end], Stroke::new(2.0, theme::ACCENT));
        paint_arrowhead(&painter, end, start, theme::ACCENT);
    }
}

/// Build the numeric-id mapping and layout for one frame.
struct Geometry {
    layout: Layout,
    note_by_num: HashMap<u64, NoteId>,
    num_by_note: HashMap<NoteId, u64>,
}

impl Geometry {
    fn build(board: &Board, now_utc_ms: i64, hide_done: bool) -> Self {
        let hidden = if hide_done {
            hidden_done_notes(board)
        } else {
            std::collections::HashSet::new()
        };
        let num_by_note: HashMap<NoteId, u64> = board
            .notes
            .iter()
            .enumerate()
            .map(|(index, note)| (note.id.clone(), index as u64))
            .collect();
        let note_by_num: HashMap<u64, NoteId> = num_by_note
            .iter()
            .map(|(id, number)| (*number, id.clone()))
            .collect();

        let notes: Vec<LayoutNote> = board
            .notes
            .iter()
            .map(|note| LayoutNote {
                id: num_by_note[&note.id],
                parent: note
                    .parent
                    .as_ref()
                    .and_then(|parent| num_by_note.get(parent).copied()),
                important: note.important,
                done: note.status == Status::Done,
                hidden: hidden.contains(&note.id),
                snoozed: is_snoozed(note, now_utc_ms),
                pinned: note.layout == crate::model::LayoutMode::Pinned,
                x: note.pos.map(|pos| pos.x).unwrap_or(0.0),
                y: note.pos.map(|pos| pos.y).unwrap_or(0.0),
                sort: note.sort,
            })
            .collect();
        let layout = layout::compute(&notes);

        Self {
            layout,
            note_by_num,
            num_by_note,
        }
    }

    fn num(&self, id: &str) -> Option<u64> {
        self.num_by_note.get(id).copied()
    }

    fn world_rect(&self, id: &str) -> Option<Rect> {
        self.layout
            .rects
            .get(&self.num(id)?)
            .map(|rect| world_rect(*rect))
    }

    fn world_rects(&self) -> HashMap<NoteId, Rect> {
        self.layout
            .rects
            .iter()
            .filter_map(|(number, rect)| {
                self.note_by_num
                    .get(number)
                    .map(|id| (id.clone(), world_rect(*rect)))
            })
            .collect()
    }

    fn screen_rect(&self, id: &str, camera: &Camera, canvas: Rect) -> Option<Rect> {
        self.world_rect(id)
            .map(|rect| screen_rect(rect, camera, canvas))
    }

    fn is_container(&self, id: &str) -> bool {
        self.num(id)
            .is_some_and(|number| self.layout.containers.contains(&number))
    }
}

/// Siblings in the order the layout shows them: open before done, important
/// first, then sort order and id.
fn display_children<'a>(board: &'a Board, parent: Option<&str>) -> Vec<&'a Note> {
    let mut children = board.children(parent);
    children.sort_by_key(|note| {
        (
            note.status == Status::Done,
            !note.important,
            note.sort,
            note.id.clone(),
        )
    });
    children
}

/// Decide where a drag of `dragged` lands when released at `world`.
///
/// * over a leaf's left or right quarter: insert before or after it;
/// * over the rest of a note (or a container's own frame): nest inside it;
/// * over empty canvas: pin at the root.
fn plan_drop(
    board: &Board,
    geometry: &Geometry,
    dragged: &[NoteId],
    world: Pos2,
    grab: Vec2,
) -> DropPlan {
    let pin = DropPlan::Pin {
        x: world.x - grab.x,
        y: world.y - grab.y,
    };
    let rects = geometry.world_rects();
    let mut candidates: Vec<(&NoteId, &Rect)> = rects
        .iter()
        .filter(|(id, rect)| {
            rect.contains(world)
                && !dragged
                    .iter()
                    .any(|moved| is_ancestor_or_self(board, moved, id))
        })
        .collect();
    candidates.sort_by(|left, right| {
        let left_area = left.1.width() * left.1.height();
        let right_area = right.1.width() * right.1.height();
        left_area
            .partial_cmp(&right_area)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let Some((target, rect)) = candidates.first().map(|(id, rect)| ((*id).clone(), **rect)) else {
        return pin;
    };
    let Some(note) = board.note(&target) else {
        return pin;
    };
    let pinned_root = note.parent.is_none() && note.layout == crate::model::LayoutMode::Pinned;
    let edge_zone = !geometry.is_container(&target) && !note.inbox && !pinned_root;
    if edge_zone {
        let fraction = (world.x - rect.left()) / rect.width().max(1.0);
        if fraction < 0.25 || fraction > 0.75 {
            let after = fraction > 0.75;
            let before = if after {
                let siblings: Vec<&Note> = display_children(board, note.parent.as_deref())
                    .into_iter()
                    .filter(|sibling| !dragged.contains(&sibling.id))
                    .collect();
                siblings
                    .iter()
                    .position(|sibling| sibling.id == target)
                    .and_then(|index| siblings.get(index + 1))
                    .map(|sibling| sibling.id.clone())
            } else {
                Some(target.clone())
            };
            return DropPlan::Place {
                parent: note.parent.clone(),
                before,
                marker: target,
                after,
            };
        }
    }
    DropPlan::Nest { target }
}

/// The commands that carry out a drop plan for the dragged notes.
fn drop_commands(
    board: &Board,
    geometry: &Geometry,
    dragged: &[NoteId],
    plan: &DropPlan,
) -> Vec<Command> {
    let mut commands = Vec::new();
    match plan {
        DropPlan::Nest { target } => {
            for id in dragged {
                if board.note(id).is_some_and(|note| !note.inbox) {
                    commands.push(Command::SetParent {
                        id: id.clone(),
                        parent: Some(target.clone()),
                        before: None,
                    });
                }
            }
        }
        DropPlan::Place { parent, before, .. } => {
            for id in dragged {
                let Some(note) = board.note(id) else {
                    continue;
                };
                if note.inbox && parent.is_some() {
                    continue;
                }
                if note.parent.is_none()
                    && parent.is_none()
                    && note.layout == crate::model::LayoutMode::Pinned
                {
                    commands.push(Command::Unpin { id: id.clone() });
                }
                commands.push(Command::SetParent {
                    id: id.clone(),
                    parent: parent.clone(),
                    before: before.clone(),
                });
            }
        }
        DropPlan::Pin { x, y } => {
            let anchor = dragged.first().and_then(|id| geometry.world_rect(id));
            for id in dragged {
                let Some(note) = board.note(id) else {
                    continue;
                };
                let offset = match (anchor, geometry.world_rect(id)) {
                    (Some(anchor), Some(rect)) => rect.min - anchor.min,
                    _ => Vec2::ZERO,
                };
                if note.parent.is_some() {
                    commands.push(Command::SetParent {
                        id: id.clone(),
                        parent: None,
                        before: None,
                    });
                }
                commands.push(Command::Pin {
                    id: id.clone(),
                    x: x + offset.x,
                    y: y + offset.y,
                });
            }
        }
    }
    commands
}

/// Done notes with no open descendants: the set "Hide done" removes.
fn hidden_done_notes(board: &Board) -> std::collections::HashSet<NoteId> {
    let mut children: HashMap<&str, Vec<&Note>> = HashMap::new();
    for note in &board.notes {
        if let Some(parent) = &note.parent {
            children.entry(parent.as_str()).or_default().push(note);
        }
    }
    fn has_open(note: &Note, children: &HashMap<&str, Vec<&Note>>, depth: usize) -> bool {
        if depth > 64 {
            return true;
        }
        note.status != Status::Done
            || children
                .get(note.id.as_str())
                .is_some_and(|kids| kids.iter().any(|kid| has_open(kid, children, depth + 1)))
    }
    board
        .notes
        .iter()
        .filter(|note| !has_open(note, &children, 0))
        .map(|note| note.id.clone())
        .collect()
}

/// True when candidate is the note itself or one of its descendants, which
/// would create a cycle on drop.
/// Notes in paint order: every note after all of its ancestors, so a nested
/// container's card never covers (or is covered by) the wrong note. Within a
/// depth, containers come before leaves.
fn paint_order<'a>(board: &'a Board, geometry: &Geometry) -> Vec<&'a Note> {
    let mut order: Vec<(usize, bool, &Note)> = board
        .notes
        .iter()
        .map(|note| (depth(board, note), !geometry.is_container(&note.id), note))
        .collect();
    order.sort_by_key(|(depth, leaf, _)| (*depth, *leaf));
    order.into_iter().map(|(_, _, note)| note).collect()
}

/// Number of ancestors of `note` (capped, so a malformed cycle cannot hang).
fn depth(board: &Board, note: &Note) -> usize {
    let mut depth = 0;
    let mut current = note.parent.as_deref();
    while let Some(parent) = current {
        depth += 1;
        if depth > 64 {
            break;
        }
        current = board.note(parent).and_then(|note| note.parent.as_deref());
    }
    depth
}

fn is_ancestor_or_self(board: &Board, note: &str, candidate: &str) -> bool {
    if note == candidate {
        return true;
    }
    let mut current = board.note(candidate).and_then(|note| note.parent.clone());
    let mut guard = 0;
    while let Some(parent) = current {
        if parent == note {
            return true;
        }
        guard += 1;
        if guard > 64 {
            return true;
        }
        current = board.note(&parent).and_then(|note| note.parent.clone());
    }
    false
}

fn world_rect(rect: layout::Rect) -> Rect {
    Rect::from_min_size(pos2(rect.x, rect.y), vec2(rect.w, rect.h))
}

fn screen_rect(rect: Rect, camera: &Camera, canvas: Rect) -> Rect {
    Rect::from_min_max(
        camera.world_to_screen(rect.min, canvas),
        camera.world_to_screen(rect.max, canvas),
    )
}

fn paint_grid(painter: &egui::Painter, camera: &Camera, canvas_rect: Rect) {
    let step = camera.grid_step();
    if !step.is_finite() || step <= 0.0 {
        return;
    }
    let world_min = camera.screen_to_world(canvas_rect.left_top(), canvas_rect);
    let world_max = camera.screen_to_world(canvas_rect.right_bottom(), canvas_rect);
    let minor = Stroke::new(1.0, theme::GRID_MINOR);
    let major = Stroke::new(1.0, theme::GRID_MAJOR);

    let first_x = (world_min.x / step).floor() as i64;
    let last_x = (world_max.x / step).ceil() as i64;
    let count_x = last_x.saturating_sub(first_x);
    if count_x <= 4096 {
        for offset in 0..=count_x {
            let index = first_x.saturating_add(offset);
            let screen_x = camera
                .world_to_screen(pos2(index as f32 * step, 0.0), canvas_rect)
                .x;
            painter.vline(
                screen_x,
                canvas_rect.y_range(),
                if index.rem_euclid(5) == 0 {
                    major
                } else {
                    minor
                },
            );
        }
    }

    let first_y = (world_min.y / step).floor() as i64;
    let last_y = (world_max.y / step).ceil() as i64;
    let count_y = last_y.saturating_sub(first_y);
    if count_y <= 4096 {
        for offset in 0..=count_y {
            let index = first_y.saturating_add(offset);
            let screen_y = camera
                .world_to_screen(pos2(0.0, index as f32 * step), canvas_rect)
                .y;
            painter.hline(
                canvas_rect.x_range(),
                screen_y,
                if index.rem_euclid(5) == 0 {
                    major
                } else {
                    minor
                },
            );
        }
    }

    let origin = camera.world_to_screen(pos2(0.0, 0.0), canvas_rect);
    let axis = Stroke::new(1.0, theme::GRID_AXIS);
    if canvas_rect.left() <= origin.x && origin.x <= canvas_rect.right() {
        painter.vline(origin.x, canvas_rect.y_range(), axis);
    }
    if canvas_rect.top() <= origin.y && origin.y <= canvas_rect.bottom() {
        painter.hline(canvas_rect.x_range(), origin.y, axis);
    }
}

fn paint_edges(
    painter: &egui::Painter,
    board: &Board,
    geometry: &Geometry,
    camera: &Camera,
    canvas_rect: Rect,
    selected: &[EdgeId],
    hovered: Option<&str>,
) {
    for edge in &board.edges {
        let Some(from) = geometry.num(&edge.from) else {
            continue;
        };
        let Some(to) = geometry.num(&edge.to) else {
            continue;
        };
        let Some(bezier) = layout::edge_geometry(from, to, &geometry.layout.rects) else {
            continue;
        };
        let points = edge_screen_points(&bezier, camera, canvas_rect);
        let is_selected = selected.contains(&edge.id);
        let is_hovered = hovered == Some(edge.id.as_str());
        let color = if is_selected {
            theme::ACCENT
        } else if is_hovered {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_MUTED
        };
        painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
            [points[0], points[1], points[2], points[3]],
            false,
            Color32::TRANSPARENT,
            Stroke::new(if is_selected || is_hovered { 2.5 } else { 1.5 }, color),
        ));
        paint_arrowhead(painter, points[3], points[2], color);
    }
}

fn edge_screen_points(geometry: &EdgeGeometry, camera: &Camera, canvas: Rect) -> [Pos2; 4] {
    [
        camera.world_to_screen(pos2(geometry.start.x, geometry.start.y), canvas),
        camera.world_to_screen(pos2(geometry.control1.x, geometry.control1.y), canvas),
        camera.world_to_screen(pos2(geometry.control2.x, geometry.control2.y), canvas),
        camera.world_to_screen(pos2(geometry.end.x, geometry.end.y), canvas),
    ]
}

fn paint_arrowhead(painter: &egui::Painter, tip: Pos2, from: Pos2, color: Color32) {
    let direction = (tip - from).normalized();
    if !direction.is_finite() {
        return;
    }
    let normal = vec2(-direction.y, direction.x);
    let back = tip - direction * 10.0;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, back + normal * 5.0, back - normal * 5.0],
        color,
        Stroke::NONE,
    ));
}

fn hit_edge(
    board: &Board,
    geometry: &Geometry,
    camera: &Camera,
    canvas_rect: Rect,
    pointer: Pos2,
) -> Option<EdgeId> {
    let mut best: Option<(f32, EdgeId)> = None;
    for edge in &board.edges {
        let Some(from) = geometry.num(&edge.from) else {
            continue;
        };
        let Some(to) = geometry.num(&edge.to) else {
            continue;
        };
        let Some(bezier) = layout::edge_geometry(from, to, &geometry.layout.rects) else {
            continue;
        };
        let points = edge_screen_points(&bezier, camera, canvas_rect);
        let distance = polyline_distance(&points, pointer);
        if distance <= EDGE_HIT_RADIUS && best.as_ref().is_none_or(|(best, _)| distance < *best) {
            best = Some((distance, edge.id.clone()));
        }
    }
    best.map(|(_, id)| id)
}

fn polyline_distance(points: &[Pos2; 4], point: Pos2) -> f32 {
    let mut best = f32::MAX;
    let mut previous = points[0];
    for step in 1..=32 {
        let current = cubic_point(points, step as f32 / 32.0);
        best = best.min(segment_distance(previous, current, point));
        previous = current;
    }
    best
}

fn cubic_point(points: &[Pos2; 4], t: f32) -> Pos2 {
    let inverse = 1.0 - t;
    let a = inverse * inverse * inverse;
    let b = 3.0 * inverse * inverse * t;
    let c = 3.0 * inverse * t * t;
    let d = t * t * t;
    pos2(
        a * points[0].x + b * points[1].x + c * points[2].x + d * points[3].x,
        a * points[0].y + b * points[1].y + c * points[2].y + d * points[3].y,
    )
}

fn segment_distance(a: Pos2, b: Pos2, point: Pos2) -> f32 {
    let ab = b - a;
    let length_squared = ab.length_sq();
    if length_squared <= f32::EPSILON {
        return (point - a).length();
    }
    let t = ((point - a).dot(ab) / length_squared).clamp(0.0, 1.0);
    (point - (a + ab * t)).length()
}

fn paint_card(
    painter: &egui::Painter,
    card: Rect,
    corner: u8,
    palette: theme::NotePalette,
    selected: bool,
    opacity: f32,
) {
    let shadow = Rect::from_min_size(card.min + vec2(0.0, 4.0), card.size());
    painter.rect_filled(shadow, corner, dim(theme::NOTE_SHADOW, opacity));
    painter.rect_filled(card, corner, dim(palette.fill, opacity));
    let stroke = if selected {
        Stroke::new(2.0, dim(theme::ACCENT, opacity.max(0.6)))
    } else {
        Stroke::new(1.0, dim(theme::NOTE_EDGE, opacity))
    };
    painter.rect_stroke(card, corner, stroke, StrokeKind::Inside);
}

fn paint_due_chip(
    painter: &egui::Painter,
    card: Rect,
    note: &Note,
    zoom: f32,
    opacity: f32,
    now_utc_ms: i64,
) -> Option<Rect> {
    let due = note.due.as_ref()?;
    let (label, state) = due_label(due, now_utc_ms)?;
    let state = if note.status == Status::Done {
        DueState::Later
    } else {
        state
    };
    let (fill, ink) = match state {
        DueState::Overdue => (theme::IMPORTANT, Color32::WHITE),
        DueState::Today => (theme::SAVE_WARN, theme::CANVAS_BG),
        DueState::Later => (theme::NOTE_SHADOW, theme::NOTE_INK),
    };
    let font_size = (11.0 * zoom).clamp(4.0, 14.0);
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    let galley = painter.layout_no_wrap(label, FontId::proportional(font_size), dim(ink, opacity));
    let pill = Rect::from_min_size(
        pos2(
            card.left() + padding,
            card.bottom() - padding - galley.size().y - 2.0 * zoom,
        ),
        galley.size() + vec2(8.0 * zoom, 2.0 * zoom),
    );
    painter.rect_filled(pill, (4.0 * zoom) as u8, dim(fill, opacity * 0.9));
    painter.galley(
        pill.min + vec2(4.0 * zoom, zoom),
        galley,
        Color32::TRANSPARENT,
    );
    Some(pill)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DueState {
    Overdue,
    Today,
    Later,
}

/// "today 16:00", "tomorrow 09:00", "Fri 16:00", "27 Nov", "27 Nov 2027",
/// shown in the due date's own wall time, with its urgency.
fn due_label(due: &TimeSpec, now_utc_ms: i64) -> Option<(String, DueState)> {
    let resolved = due.resolve().ok()?;
    let local: jiff::civil::DateTime = due.local.parse().ok()?;
    let zone = jiff::tz::TimeZone::get(&due.tz).ok()?;
    let today = zone
        .to_datetime(jiff::Timestamp::from_millisecond(now_utc_ms).ok()?)
        .date();
    let days = i64::from(today.until(local.date()).ok()?.get_days());
    let time = format!("{:02}:{:02}", local.hour(), local.minute());
    let label = match days {
        0 => format!("today {time}"),
        1 => format!("tomorrow {time}"),
        -1 => format!("yesterday {time}"),
        2..=6 => format!("{} {time}", weekday_short(local.date().weekday())),
        _ if local.year() == today.year() => format!(
            "{} {} {}",
            weekday_short(local.date().weekday()),
            local.day(),
            month_short(local.month())
        ),
        _ => format!(
            "{} {} {} {}",
            weekday_short(local.date().weekday()),
            local.day(),
            month_short(local.month()),
            local.year()
        ),
    };
    let state = if resolved.utc_ms <= now_utc_ms {
        DueState::Overdue
    } else if days == 0 {
        DueState::Today
    } else {
        DueState::Later
    };
    Some((label, state))
}

fn weekday_short(weekday: jiff::civil::Weekday) -> &'static str {
    use jiff::civil::Weekday;
    match weekday {
        Weekday::Monday => "Mon",
        Weekday::Tuesday => "Tue",
        Weekday::Wednesday => "Wed",
        Weekday::Thursday => "Thu",
        Weekday::Friday => "Fri",
        Weekday::Saturday => "Sat",
        Weekday::Sunday => "Sun",
    }
}

fn month_short(month: i8) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .get(usize::try_from(month - 1).unwrap_or(0))
        .copied()
        .unwrap_or("?")
}

fn paint_snooze_mark(painter: &egui::Painter, card: Rect, zoom: f32, opacity: f32) {
    let font_size = (12.0 * zoom).clamp(4.0, 14.0);
    painter.text(
        pos2(card.right() - 8.0 * zoom, card.bottom() - 8.0 * zoom),
        Align2::RIGHT_BOTTOM,
        "z",
        FontId::proportional(font_size),
        dim(theme::TEXT_MUTED, opacity),
    );
}

/// The title strip at the top of every card.
fn header_rect(screen: Rect, zoom: f32) -> Rect {
    let height = (CONTAINER_HEADER * zoom).clamp(10.0, (screen.height() * 0.5).max(10.0));
    Rect::from_min_size(screen.min, vec2(screen.width(), height))
}

/// The importance slot ("!") at the right of a header.
fn important_rect(header: Rect, zoom: f32) -> Rect {
    let side = (CHECKBOX_SIZE * zoom).clamp(6.0, header.height() * 0.8);
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    Rect::from_min_size(
        pos2(
            header.right() - padding - side,
            header.center().y - side * 0.5,
        ),
        vec2(side, side),
    )
}

/// The "+" (new note inside) slot of a container header: left of the "!",
/// or in its place on the Inbox, which has no "!".
fn add_rect(header: Rect, zoom: f32, inbox: bool) -> Rect {
    let bang = important_rect(header, zoom);
    if inbox {
        return bang;
    }
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    bang.translate(vec2(-(bang.width() + padding * 0.5), 0.0))
}

/// The done checkbox at the left of a header.
fn checkbox_rect(header: Rect, zoom: f32) -> Rect {
    let side = (CHECKBOX_SIZE * zoom).clamp(6.0, header.height() * 0.8);
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    Rect::from_min_size(
        pos2(header.left() + padding, header.center().y - side * 0.5),
        vec2(side, side),
    )
}

fn paint_checkbox(
    painter: &egui::Painter,
    rect: Rect,
    done: bool,
    closed: bool,
    ink: Color32,
    opacity: f32,
) {
    let corner = (rect.width() * 0.2) as u8;
    if closed {
        // Closed (won't do): a muted box with a cross instead of a tick.
        painter.rect_filled(rect, corner, dim(theme::TEXT_MUTED, opacity));
        let inset = rect.shrink(rect.width() * 0.26);
        let stroke = Stroke::new(
            (rect.width() * 0.14).max(1.0),
            dim(theme::CANVAS_BG, opacity),
        );
        painter.line_segment([inset.left_top(), inset.right_bottom()], stroke);
        painter.line_segment([inset.right_top(), inset.left_bottom()], stroke);
    } else if done {
        painter.rect_filled(rect, corner, dim(theme::ACCENT, opacity));
        let width = rect.width();
        let points = vec![
            rect.left_top() + vec2(width * 0.22, width * 0.52),
            rect.left_top() + vec2(width * 0.42, width * 0.72),
            rect.left_top() + vec2(width * 0.78, width * 0.30),
        ];
        painter.add(egui::Shape::line(
            points,
            Stroke::new((width * 0.14).max(1.0), dim(theme::CANVAS_BG, opacity)),
        ));
    } else {
        painter.rect_stroke(
            rect,
            corner,
            Stroke::new((rect.width() * 0.09).max(1.0), dim(ink, opacity * 0.7)),
            StrokeKind::Inside,
        );
    }
}

/// (done, total) over a container's direct children.
fn child_progress(board: &Board, id: &str) -> Option<(usize, usize)> {
    let children = board
        .notes
        .iter()
        .filter(|note| note.parent.as_deref() == Some(id));
    let (done, total) = children.fold((0, 0), |(done, total), note| {
        (done + usize::from(note.status == Status::Done), total + 1)
    });
    (total > 0).then_some((done, total))
}

/// Ctrl+Shift+G: move each selected container's children to its parent, in
/// its place, then delete the empty container. The Inbox is never ungrouped.
fn ungroup_commands(board: &Board, targets: &[NoteId]) -> Vec<Command> {
    let mut commands = Vec::new();
    for id in targets {
        let Some(container) = board.note(id) else {
            continue;
        };
        if container.inbox {
            continue;
        }
        let children = display_children(board, Some(id));
        if children.is_empty() {
            continue;
        }
        if container.parent.is_none() && container.layout == crate::model::LayoutMode::Pinned {
            commands.push(Command::Unpin { id: id.clone() });
        }
        for child in children {
            commands.push(Command::SetParent {
                id: child.id.clone(),
                parent: container.parent.clone(),
                before: Some(id.clone()),
            });
        }
        commands.push(Command::Delete { id: id.clone() });
    }
    commands
}

/// Mark every target important, or clear the flag when all already have it.
fn toggle_important_commands(board: &Board, targets: &[NoteId]) -> Vec<Command> {
    let notes: Vec<&Note> = targets.iter().filter_map(|id| board.note(id)).collect();
    let important = !notes.iter().all(|note| note.important);
    notes
        .iter()
        .filter(|note| note.important != important)
        .map(|note| Command::SetImportant {
            id: note.id.clone(),
            important,
        })
        .collect()
}

/// Complete every open target, or reopen them all when every target is done.
/// Close (won't do) every target that is not already closed or the Inbox.
fn close_commands(board: &Board, targets: &[NoteId]) -> Vec<Command> {
    targets
        .iter()
        .filter_map(|id| board.note(id))
        .filter(|note| !note.inbox && !note.closed)
        .map(|note| Command::Close {
            id: note.id.clone(),
        })
        .collect()
}

fn toggle_done_commands(board: &Board, targets: &[NoteId]) -> Vec<Command> {
    let notes: Vec<&Note> = targets
        .iter()
        .filter_map(|id| board.note(id))
        .filter(|note| !note.inbox)
        .collect();
    if notes.is_empty() {
        return Vec::new();
    }
    if notes.iter().all(|note| note.status == Status::Done) {
        notes
            .iter()
            .map(|note| Command::Reopen {
                id: note.id.clone(),
            })
            .collect()
    } else {
        notes
            .iter()
            .filter(|note| note.status != Status::Done)
            .map(|note| Command::Complete {
                id: note.id.clone(),
            })
            .collect()
    }
}

/// Centre of the link handle: on the note's right border, half outside the
/// card so it never covers the text.
fn link_handle_center(screen: Rect) -> Pos2 {
    pos2(screen.right(), screen.center().y)
}

/// Where the line from `rect`'s centre towards `from` crosses its border.
fn border_point(rect: Rect, from: Pos2) -> Pos2 {
    let center = rect.center();
    let direction = from - center;
    if direction.length_sq() <= f32::EPSILON {
        return center;
    }
    let scale_x = if direction.x.abs() > f32::EPSILON {
        (rect.width() * 0.5) / direction.x.abs()
    } else {
        f32::INFINITY
    };
    let scale_y = if direction.y.abs() > f32::EPSILON {
        (rect.height() * 0.5) / direction.y.abs()
    } else {
        f32::INFINITY
    };
    center + direction * scale_x.min(scale_y).min(1.0)
}

/// Largest sticky text size, in world units.
const BODY_TEXT_MAX: f32 = 32.0;
/// Largest container text size, in world units: below a sticky's text.
const CONTAINER_TEXT_MAX: f32 = 20.0;
/// Smallest note text size, in world units. Small enough that any realistic
/// text fits its note; zoom in to read it.
const BODY_TEXT_MIN: f32 = 0.05;
/// Largest on-screen font size, in points: egui rasterizes every glyph.
const MAX_SCREEN_FONT: f32 = 400.0;
/// Cards smaller than this on screen (points) are drawn without controls.
const MIN_DETAILED_CARD: f32 = 24.0;
/// Text smaller than this on screen (points) is not drawn: zoom in to read it.
const MIN_PAINTED_TEXT: f32 = 2.0;

/// The area a sticky's body text fills: below the corner controls and above
/// the due chip or snooze mark.
fn leaf_body_rect(
    card: Rect,
    checkbox: Rect,
    chip: Option<Rect>,
    snoozed: bool,
    zoom: f32,
) -> Rect {
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    let top = checkbox.bottom() + padding * 0.25;
    let mut bottom = card.bottom() - padding;
    if let Some(chip) = chip {
        bottom = bottom.min(chip.top() - 2.0 * zoom);
    }
    if snoozed {
        bottom = bottom.min(card.bottom() - (8.0 + 14.0) * zoom);
    }
    Rect::from_min_max(
        pos2(card.left() + padding, top),
        pos2(card.right() - padding, bottom.max(top)),
    )
}

/// Decode an image file into a texture no larger than 512 px on a side.
fn load_thumbnail(
    ctx: &egui::Context,
    path: &std::path::Path,
    name: &str,
) -> Option<egui::TextureHandle> {
    let image = image::open(path).ok()?.thumbnail(512, 512).to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    Some(ctx.load_texture(
        format!("attachment:{name}"),
        color,
        egui::TextureOptions::LINEAR,
    ))
}

/// A near-square grid of `count` equal cells filling `area`, row by row.
fn gallery_cells(area: Rect, count: usize, gap: f32) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    let cols = (count as f32).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    let width = ((area.width() - gap * (cols - 1) as f32) / cols as f32).max(0.0);
    let height = ((area.height() - gap * (rows - 1) as f32) / rows as f32).max(0.0);
    (0..count)
        .map(|index| {
            let (row, col) = (index / cols, index % cols);
            Rect::from_min_size(
                pos2(
                    area.left() + col as f32 * (width + gap),
                    area.top() + row as f32 * (height + gap),
                ),
                vec2(width, height),
            )
        })
        .collect()
}

/// Split a sticky's body between an image (top) and its text (below).
fn split_for_image(body: Rect, has_text: bool) -> (Rect, Rect) {
    if !has_text {
        return (
            body,
            Rect::from_min_max(body.left_bottom(), body.right_bottom()),
        );
    }
    let split = body.top() + body.height() * 0.6;
    (
        Rect::from_min_max(body.min, pos2(body.right(), split)),
        Rect::from_min_max(pos2(body.left(), split), body.max),
    )
}

/// The attachment chip at a sticky's bottom-right: "📎 2".
fn paint_attachment_chip(
    painter: &egui::Painter,
    card: Rect,
    note: &Note,
    zoom: f32,
    opacity: f32,
) -> Option<Rect> {
    if note.attachments.is_empty() {
        return None;
    }
    let font_size = (11.0 * zoom).clamp(4.0, 14.0);
    let padding = (theme::NOTE_PADDING * zoom).max(2.0);
    let label = format!("📎 {}", note.attachments.len());
    let galley = painter.layout_no_wrap(
        label,
        FontId::proportional(font_size),
        dim(theme::NOTE_INK, opacity),
    );
    let size = galley.size() + vec2(8.0 * zoom, 2.0 * zoom);
    let pill = Rect::from_min_size(
        pos2(
            card.right() - padding - size.x,
            card.bottom() - padding - galley.size().y - 2.0 * zoom,
        ),
        size,
    );
    painter.rect_filled(
        pill,
        (4.0 * zoom) as u8,
        dim(theme::NOTE_SHADOW, opacity * 0.9),
    );
    painter.galley(
        pill.min + vec2(4.0 * zoom, zoom),
        galley,
        Color32::TRANSPARENT,
    );
    Some(pill)
}

/// A web link inside note text: its byte range and the URL it opens.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TextLink {
    range: std::ops::Range<usize>,
    url: String,
}

/// The http(s):// and www. links in `text`. Brackets or quotes stuck to the
/// front of a word, and the punctuation that usually ends a sentence ("see
/// https://x.com."), are not part of the link.
fn find_links(text: &str) -> Vec<TextLink> {
    let mut links = Vec::new();
    let mut offset = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let start = offset;
        offset += word.len();
        let word = word.trim_end();
        let core = word.trim_start_matches(['(', '[', '{', '"', '\'', '<']);
        let lead = word.len() - core.len();
        let core =
            core.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '"', '\'', '>']);
        let lower = core.to_ascii_lowercase();
        let url = if ["http://", "https://"]
            .iter()
            .any(|prefix| lower.len() > prefix.len() && lower.starts_with(prefix))
        {
            core.to_owned()
        } else if lower.len() > 4 && lower.starts_with("www.") {
            format!("https://{core}")
        } else {
            continue;
        };
        let begin = start + lead;
        links.push(TextLink {
            range: begin..begin + core.len(),
            url,
        });
    }
    links
}

/// Colour of links in note text: a dark blue that reads on every sticky.
fn link_color(text_color: Color32) -> Color32 {
    Color32::from_rgba_unmultiplied(0x1d, 0x4e, 0xd8, text_color.a())
}

fn body_job(text: &str, size: f32, color: Color32, wrap_width: f32) -> egui::text::LayoutJob {
    let font_id = FontId::proportional(size);
    let plain = egui::TextFormat::simple(font_id.clone(), color);
    let link = egui::TextFormat {
        color: link_color(color),
        underline: Stroke::new((size * 0.06).max(0.5), link_color(color)),
        ..egui::TextFormat::simple(font_id, color)
    };
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for found in find_links(text) {
        job.append(&text[at..found.range.start], 0.0, plain.clone());
        job.append(&text[found.range.clone()], 0.0, link.clone());
        at = found.range.end;
    }
    job.append(&text[at..], 0.0, plain);
    job.wrap.max_width = wrap_width;
    job.halign = egui::Align::Center;
    // The editor keeps trailing spaces while typing; keep them here too so the
    // text does not move when editing starts or ends.
    job.keep_trailing_whitespace = true;
    job
}

/// The layouter the inline editor uses: the same job as [paint_body_text], so
/// text sits in the same place while editing and after. `world_size` is the
/// fitted size at zoom 1.
fn body_layouter(
    world_size: f32,
    zoom: f32,
    color: Color32,
) -> impl FnMut(&Ui, &dyn egui::TextBuffer, f32) -> std::sync::Arc<egui::Galley> {
    move |ui: &Ui, text: &dyn egui::TextBuffer, wrap_width: f32| {
        ui.fonts_mut(|fonts| {
            let job = frozen_body_job(
                &mut |job| fonts.layout_job(job),
                text.as_str(),
                world_size,
                zoom,
                color,
                wrap_width,
            );
            fonts.layout_job(job)
        })
    }
}

/// The body layout at the current zoom, with its line breaks decided at
/// zoom 1. Letter widths do not scale exactly with zoom (hinting, pixel rounding),
/// so wrapping at the screen width moves words between lines as the zoom
/// changes. Instead the text is wrapped once in world units and each wrap
/// point's space becomes a newline, so the text only grows and shrinks. The
/// character count is unchanged, so editor cursors and link offsets still map.
fn frozen_body_job(
    layout: &mut dyn FnMut(egui::text::LayoutJob) -> std::sync::Arc<egui::Galley>,
    text: &str,
    world_size: f32,
    zoom: f32,
    color: Color32,
    screen_wrap: f32,
) -> egui::text::LayoutJob {
    let zoom = zoom.max(1e-3);
    let world = layout(body_job(text, world_size, color, screen_wrap / zoom));
    let mut chars: Vec<char> = text.chars().collect();
    let mut at = 0usize;
    let last = world.rows.len().saturating_sub(1);
    for (index, row) in world.rows.iter().enumerate() {
        at += usize::from(row.char_count_including_newline());
        if index < last
            && !row.ends_with_newline
            && let Some(c) = at.checked_sub(1).and_then(|i| chars.get_mut(i))
            && c.is_whitespace()
        {
            *c = '\n';
        }
    }
    let frozen: String = chars.into_iter().collect();
    let screen_size = (world_size * zoom).clamp(0.01, MAX_SCREEN_FONT);
    // Slack so rounding never re-wraps a frozen line; a word too long for
    // the note (no space to break at) still wraps.
    body_job(&frozen, screen_size, color, screen_wrap * 1.05)
}

/// The inline note editor: exactly `rect`, text centred like the painted body.
fn body_editor<'t>(
    buffer: &'t mut String,
    rect: Rect,
    font_size: f32,
    layouter: &'t mut dyn FnMut(&Ui, &dyn egui::TextBuffer, f32) -> std::sync::Arc<egui::Galley>,
) -> egui::TextEdit<'t> {
    egui::TextEdit::multiline(buffer)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .background_color(Color32::TRANSPARENT)
        // The layouter decides the text layout; the font sets the caret height.
        .font(FontId::proportional(font_size))
        .desired_width(rect.width())
        // The default is four rows, which makes the editor taller than the
        // body rect and pushes centred text down.
        .desired_rows(1)
        .align(Align2::CENTER_CENTER)
        .min_size(rect.size())
        .layouter(layouter)
}

/// The largest font size (in screen points) at which `text` fits `rect`
/// when wrapped. The search lays the text out at zoom 1 (world units), so its
/// layouts stay in egui's cache while the user zooms; only the final layout
/// at the screen size changes with zoom.
#[cfg(test)]
fn fit_font_size(painter: &egui::Painter, text: &str, rect: Rect, max: f32, zoom: f32) -> f32 {
    // Never 0 (egui cannot lay out a zero-size font) and never so large that
    // glyphs cannot be rasterized; deep zoom shows a few big letters anyway.
    (fit_world_size(painter, text, rect, max, zoom) * zoom).clamp(0.01, MAX_SCREEN_FONT)
}

/// The fitted text size in world units (zoom 1) for a screen rect at `zoom`.
fn fit_world_size(painter: &egui::Painter, text: &str, rect: Rect, max: f32, zoom: f32) -> f32 {
    let zoom = zoom.max(1e-3);
    if text.trim().is_empty() {
        return max;
    }
    let world = rect.size() / zoom;
    let fits = |size: f32| {
        let galley = painter.layout_job(body_job(text, size, Color32::WHITE, world.x));
        galley.size().x <= world.x + 0.5 && galley.size().y <= world.y + 0.5
    };
    if fits(max) {
        return max;
    }
    // Bisect in log space: the range spans several orders of magnitude.
    let (mut low, mut high) = (BODY_TEXT_MIN.ln(), max.ln());
    for _ in 0..12 {
        let mid = (low + high) * 0.5;
        if fits(mid.exp()) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low.exp()
}

/// Paint a note's whole text, centred and sized to fill `rect`.
#[allow(clippy::too_many_arguments)]
fn paint_body_text(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    max: f32,
    zoom: f32,
    color: Color32,
    done: bool,
    clip: Rect,
) -> Option<(std::sync::Arc<egui::Galley>, Pos2)> {
    if text.trim().is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return None;
    }
    let world_size = fit_world_size(painter, text, rect, max, zoom);
    let size = world_size * zoom;
    if size < MIN_PAINTED_TEXT {
        // Too small to read, and laying it out every frame only costs time:
        // draw faint bars where the text is, so the note does not look empty.
        paint_text_placeholder(&painter.with_clip_rect(rect.intersect(clip)), rect, color);
        return None;
    }
    let job = frozen_body_job(
        &mut |job| painter.layout_job(job),
        text,
        world_size,
        zoom,
        color,
        rect.width(),
    );
    let galley = painter.layout_job(job);
    let origin = rect.center() - galley.rect.center().to_vec2();
    let painter = painter.with_clip_rect(rect.intersect(clip));
    if done {
        let stroke = Stroke::new((1.2 * zoom).clamp(0.6, 2.0), color);
        for row in &galley.rows {
            let row_rect = row.rect().translate(origin.to_vec2());
            if row_rect.width() > 0.0 {
                painter.hline(row_rect.x_range(), row_rect.center().y, stroke);
            }
        }
    }
    painter.galley(origin, galley.clone(), color);
    Some((galley, origin))
}

/// Three faint bars of decreasing width standing in for unreadably small text.
fn paint_text_placeholder(painter: &egui::Painter, rect: Rect, color: Color32) {
    if rect.width() < 3.0 || rect.height() < 3.0 {
        return;
    }
    let fill = color.gamma_multiply(0.35);
    let bar = (rect.height() * 0.12).max(1.0);
    let gap = bar * 0.9;
    let total = 3.0 * bar + 2.0 * gap;
    let mut top = rect.center().y - total * 0.5;
    for fraction in [0.9, 0.75, 0.5] {
        let width = rect.width() * fraction;
        let bar_rect =
            Rect::from_min_size(pos2(rect.center().x - width * 0.5, top), vec2(width, bar));
        painter.rect_filled(bar_rect, bar * 0.5, fill);
        top += bar + gap;
    }
}

/// Opacity for a note: only an active snooze dims it.
pub fn opacity_for(note: &Note, now_utc_ms: i64) -> f32 {
    if is_snoozed(note, now_utc_ms) {
        SNOOZE_OPACITY
    } else {
        1.0
    }
}

fn is_snoozed(note: &Note, now_utc_ms: i64) -> bool {
    note.snooze
        .as_ref()
        .and_then(|snooze| snooze.resolve().ok())
        .is_some_and(|resolved| resolved.utc_ms > now_utc_ms)
}

fn dim(color: Color32, opacity: f32) -> Color32 {
    color.gamma_multiply(opacity.clamp(0.0, 1.0))
}

fn snooze_after(now_utc_ms: i64, minutes: i64, tz: &str) -> Option<TimeSpec> {
    let target = now_utc_ms.checked_add(minutes.checked_mul(60_000)?)?;
    time_spec_at(target, tz)
}

fn snooze_tomorrow(now_utc_ms: i64, tz: &str) -> Option<TimeSpec> {
    let (_, end) = crate::time::today_bounds(now_utc_ms, tz).ok()?;
    time_spec_at(end.checked_add(9 * 60 * 60 * 1000)?, tz)
}

fn time_spec_at(utc_ms: i64, tz: &str) -> Option<TimeSpec> {
    let zone = jiff::tz::TimeZone::get(tz).ok()?;
    let timestamp = jiff::Timestamp::from_millisecond(utc_ms).ok()?;
    let local = zone.to_datetime(timestamp);
    Some(TimeSpec {
        local: format!("{local:.0}"),
        tz: tz.to_owned(),
    })
}

/// True when the pointer is over the board itself, not over a floating panel,
/// popup or menu drawn above it.
fn on_board_layer(ui: &Ui, pointer: Pos2) -> bool {
    ui.ctx()
        .layer_id_at(pointer)
        .is_none_or(|layer| layer == ui.layer_id())
}

fn surrender_focus(ctx: &egui::Context) {
    if let Some(focused) = ctx.memory(|memory| memory.focused()) {
        ctx.memory_mut(|memory| memory.surrender_focus(focused));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StorePaths, schema, scratch_dir};

    const TZ: &str = "Europe/London";

    /// Run `check` with a painter whose fonts are loaded.
    fn with_painter(check: impl FnOnce(&egui::Painter)) {
        let ctx = egui::Context::default();
        let mut check = Some(check);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            if let Some(check) = check.take() {
                check(ui.painter());
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn short_sticky_text_is_large_and_long_text_shrinks_to_fit() {
        with_painter(|painter| {
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(232.0, 110.0));
            let short = fit_font_size(painter, "Milk", rect, BODY_TEXT_MAX, 1.0);
            assert_eq!(short, BODY_TEXT_MAX);
            let text = "Call the bank about the mortgage renewal and ask about \
                        fixed rates, fees and whether overpayments are allowed";
            let long = fit_font_size(painter, text, rect, BODY_TEXT_MAX, 1.0);
            assert!(long < short && long >= BODY_TEXT_MIN, "{long}");
            let galley = painter.layout_job(body_job(text, long, Color32::WHITE, rect.width()));
            assert!(galley.size().y <= rect.height() + 0.5);
            assert!(galley.size().x <= rect.width() + 0.5);
        });
    }

    #[test]
    fn very_long_text_keeps_shrinking_until_it_all_fits() {
        with_painter(|painter| {
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(232.0, 110.0));
            let text = "a long sentence with plenty of words in it. ".repeat(60);
            let size = fit_font_size(painter, &text, rect, BODY_TEXT_MAX, 1.0);
            assert!(size < 8.0, "{size}");
            let galley = painter.layout_job(body_job(&text, size, Color32::WHITE, rect.width()));
            assert!(
                galley.size().y <= rect.height() + 0.5,
                "{:?}",
                galley.size()
            );
            assert!(galley.size().x <= rect.width() + 0.5, "{:?}", galley.size());
        });
    }

    #[test]
    fn links_are_found_without_surrounding_punctuation() {
        let text = "See https://example.com/a?b=1. and (www.rust-lang.org), not http:// or wwwx";
        let links = find_links(text);
        assert_eq!(links.len(), 2, "{links:?}");
        assert_eq!(&text[links[0].range.clone()], "https://example.com/a?b=1");
        assert_eq!(links[0].url, "https://example.com/a?b=1");
        assert_eq!(&text[links[1].range.clone()], "www.rust-lang.org");
        assert_eq!(links[1].url, "https://www.rust-lang.org");
        let job = body_job(text, 12.0, Color32::BLACK, 200.0);
        assert_eq!(job.text, text, "highlighting keeps the text unchanged");
        assert!(job.sections.len() >= 4);
    }

    #[test]
    fn the_gallery_tiles_every_image_inside_the_area() {
        let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(200.0, 100.0));
        let cells = gallery_cells(area, 5, 4.0);
        assert_eq!(cells.len(), 5);
        // Five images: three columns, two rows.
        assert_eq!(cells[0].top(), cells[2].top());
        assert!(cells[3].top() > cells[0].bottom());
        for cell in &cells {
            assert!(area.expand(0.01).contains_rect(*cell), "{cell:?}");
        }
        assert_eq!(gallery_cells(area, 1, 4.0), vec![area]);
    }

    #[test]
    fn line_breaks_do_not_change_while_zooming_from_100_to_111_percent() {
        with_painter(|painter| {
            let text = "Call the bank about the mortgage renewal and ask about fixed \
                        rates, fees and whether overpayments are allowed this year";
            let world = Rect::from_min_size(Pos2::ZERO, vec2(232.0, 110.0));
            let world_size = fit_world_size(painter, text, world, BODY_TEXT_MAX, 1.0);
            let rows_at = |zoom: f32| -> Vec<usize> {
                let job = frozen_body_job(
                    &mut |job| painter.layout_job(job),
                    text,
                    world_size,
                    zoom,
                    Color32::WHITE,
                    world.width() * zoom,
                );
                painter
                    .layout_job(job)
                    .rows
                    .iter()
                    .map(|row| usize::from(row.char_count_including_newline()))
                    .collect()
            };
            let at_100 = rows_at(1.0);
            assert!(at_100.len() > 1, "the text wraps: {at_100:?}");
            for step in 0..=44 {
                let zoom = 1.0 + step as f32 * 0.0025;
                assert_eq!(rows_at(zoom), at_100, "zoom {zoom}");
                // The fitted size is the same at every zoom too.
                let screen = Rect::from_min_size(Pos2::ZERO, world.size() * zoom);
                let fitted = fit_world_size(painter, text, screen, BODY_TEXT_MAX, zoom);
                assert!((fitted - world_size).abs() < 1e-3, "zoom {zoom}: {fitted}");
            }
        });
    }

    #[test]
    fn container_text_tops_out_below_sticky_text() {
        with_painter(|painter| {
            let band = Rect::from_min_size(Pos2::ZERO, vec2(180.0, 32.0));
            let size = fit_font_size(painter, "Work", band, CONTAINER_TEXT_MAX, 1.0);
            assert_eq!(size, CONTAINER_TEXT_MAX);
            let long = fit_font_size(
                painter,
                "Everything for the Q4 launch, including the slide deck",
                band,
                CONTAINER_TEXT_MAX,
                1.0,
            );
            assert!(
                (BODY_TEXT_MIN..CONTAINER_TEXT_MAX).contains(&long),
                "{long}"
            );
        });
    }

    #[test]
    fn the_fitted_size_scales_with_zoom() {
        with_painter(|painter| {
            let text = "A sticky with a handful of words on it";
            let world = Rect::from_min_size(Pos2::ZERO, vec2(232.0, 110.0));
            let at_one = fit_font_size(painter, text, world, BODY_TEXT_MAX, 1.0);
            let zoomed = Rect::from_min_size(Pos2::ZERO, world.size() * 2.0);
            let at_two = fit_font_size(painter, text, zoomed, BODY_TEXT_MAX, 2.0);
            assert!((at_two / at_one - 2.0).abs() < 0.25, "{at_one} {at_two}");
        });
    }

    #[test]
    fn editor_text_sits_exactly_where_the_painted_text_does() {
        let rect = Rect::from_min_size(pos2(100.0, 100.0), vec2(232.0, 110.0));
        for text in [
            "hello world",
            "Buy milk and eggs and then go home",
            "line one\nline two",
            "trailing ",
        ] {
            let ctx = egui::Context::default();
            let mut buffer = text.to_owned();
            let mut rows = None;
            // Two frames: the first loads the fonts.
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let painter = ui.painter();
                    let size = fit_font_size(painter, &buffer, rect, BODY_TEXT_MAX, 1.0);
                    let job = frozen_body_job(
                        &mut |job| painter.layout_job(job),
                        &buffer,
                        size,
                        1.0,
                        Color32::WHITE,
                        rect.width(),
                    );
                    let galley = painter.layout_job(job);
                    let origin = rect.center() - galley.rect.center().to_vec2();
                    let painted = galley.rows[0].rect().translate(origin.to_vec2());
                    let mut layouter = body_layouter(size, 1.0, Color32::WHITE);
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let edit = body_editor(&mut buffer, rect, size, &mut layouter).show(&mut child);
                    let offset = edit.galley_pos.to_vec2() - vec2(edit.galley.rect.left(), 0.0);
                    let edited = edit.galley.rows[0].rect().translate(offset);
                    rows = Some((painted, edited, edit.response.rect));
                });
                out.textures_delta.clear();
            }
            let (painted, edited, editor) = rows.expect("ran");
            assert!(
                (painted.min - edited.min).length() < 0.5,
                "{text:?}: painted {painted:?}, edited {edited:?}"
            );
            assert_eq!(editor.height(), rect.height(), "{text:?}");
        }
    }

    fn store(name: &str) -> Store {
        let paths = StorePaths::from_home(scratch_dir(name));
        schema::open_board(&paths).expect("board opens")
    }

    #[test]
    fn a_nested_container_paints_after_its_parent_whatever_the_load_order() {
        let mut store = store("paint-order");
        let outer = add_note(&mut store, "outer", None);
        let inner = add_note(&mut store, "inner", Some(&outer));
        let leaf = add_note(&mut store, "leaf", Some(&inner));
        let mut board = Board::load(store.connection()).expect("load");
        // Database order is sort_order then a random id; put the worst case first.
        board.notes.sort_by_key(|note| match note.id.as_str() {
            id if id == leaf => 0,
            id if id == inner => 1,
            _ => 2,
        });
        let geometry = Geometry::build(&board, 0, false);
        let order: Vec<&str> = paint_order(&board, &geometry)
            .iter()
            .map(|note| note.id.as_str())
            .collect();
        let at = |id: &str| order.iter().position(|o| *o == id).expect("painted");
        assert!(at(&outer) < at(&inner), "{order:?}");
        assert!(at(&inner) < at(&leaf), "{order:?}");
    }

    fn board_and_root(store: &mut Store) -> (Board, NoteId) {
        let applied = store
            .apply(
                &[Command::AddNote {
                    text: "parent".to_owned(),
                    parent: None,
                    container: None,
                    at_root: true,
                    due: None,
                    remind: None,
                    important: false,
                    source: "test".to_owned(),
                }],
                crate::command::Actor::Human,
                None,
            )
            .expect("add");
        let id = applied.new_ids.notes[0].clone();
        (Board::load(store.connection()).expect("load"), id)
    }

    fn add_note(store: &mut Store, text: &str, parent: Option<&str>) -> NoteId {
        store
            .apply(
                &[Command::AddNote {
                    text: text.to_owned(),
                    parent: parent.map(str::to_owned),
                    container: None,
                    at_root: true,
                    due: None,
                    remind: None,
                    important: false,
                    source: "test".to_owned(),
                }],
                crate::command::Actor::Human,
                None,
            )
            .expect("add note")
            .new_ids
            .notes[0]
            .clone()
    }

    #[test]
    fn geometry_hides_done_leaves_and_marks_containers() {
        let mut store = store("board-geometry");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 1_800_000_000_000, true);
        assert!(
            geometry.is_container(&root),
            "a note with children is a container"
        );
        assert!(geometry.world_rect(&child).is_some());

        store
            .apply(
                &[Command::Complete { id: child.clone() }],
                crate::command::Actor::Human,
                None,
            )
            .expect("complete");
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 1_800_000_000_000, true);
        assert!(
            geometry.world_rect(&child).is_none(),
            "a done leaf has no rect when done notes are hidden"
        );
    }

    #[test]
    fn root_drop_pins_at_the_pointer() {
        let mut store = store("board-pin");
        let (board, root) = board_and_root(&mut store);
        let geometry = Geometry::build(&board, 0, false);
        let mut view = BoardView::new();
        view.drag = Some(NoteDrag {
            id: root.clone(),
            grab: vec2(10.0, 5.0),
            moved: true,
            reselect: false,
        });
        let commands = view.commit_note_drop(&board, &geometry, pos2(300.0, 200.0));
        assert!(matches!(
            commands.as_slice(),
            [Command::Pin { id, x, y }]
                if id == &root && (*x - 290.0).abs() < 0.01 && (*y - 195.0).abs() < 0.01
        ));
    }

    #[test]
    fn child_drop_reparents_to_the_container_under_the_pointer() {
        let mut store = store("board-reparent");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rects = geometry.world_rects();
        let mut view = BoardView::new();
        view.drag = Some(NoteDrag {
            id: child.clone(),
            grab: Vec2::ZERO,
            moved: true,
            reselect: false,
        });
        let commands = view.commit_note_drop(&board, &geometry, rects[&root].center());
        assert!(matches!(
            commands.as_slice(),
            [Command::SetParent { id, parent: Some(target), .. }] if id == &child && target == &root
        ));
    }

    #[test]
    fn child_drop_on_itself_unparents() {
        let mut store = store("board-self-drop");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rects = geometry.world_rects();
        let mut view = BoardView::new();
        view.drag = Some(NoteDrag {
            id: child.clone(),
            grab: Vec2::ZERO,
            moved: true,
            reselect: false,
        });
        let commands = view.commit_note_drop(&board, &geometry, rects[&child].center());
        // The parent container is also under the pointer, so the result may be
        // the current parent, but never the note itself.
        assert!(matches!(
            commands.as_slice(),
            [Command::SetParent { id, parent, .. }]
                if id == &child && parent.as_deref() != Some(child.as_str())
        ));
    }

    #[test]
    fn child_drop_on_a_descendant_is_never_the_target() {
        let mut store = store("board-descendant-drop");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        let grandchild = add_note(&mut store, "grandchild", Some(&child));
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rects = geometry.world_rects();
        let mut view = BoardView::new();
        view.drag = Some(NoteDrag {
            id: child.clone(),
            grab: Vec2::ZERO,
            moved: true,
            reselect: false,
        });
        let commands = view.commit_note_drop(&board, &geometry, rects[&grandchild].center());
        assert!(matches!(
            commands.as_slice(),
            [Command::SetParent { id, parent, .. }]
                if id == &child
                    && parent.as_deref() != Some(child.as_str())
                    && parent.as_deref() != Some(grandchild.as_str())
        ));
    }

    #[test]
    fn snoozed_notes_are_dimmed_until_the_snooze_expires() {
        let mut store = store("board-opacity");
        let (board, root) = board_and_root(&mut store);
        let note = board.note(&root).expect("note").clone();
        assert_eq!(opacity_for(&note, 0), 1.0);

        store
            .apply(
                &[Command::Snooze {
                    id: note.id.clone(),
                    until: TimeSpec {
                        local: "2030-01-01T09:00:00".to_owned(),
                        tz: TZ.to_owned(),
                    },
                }],
                crate::command::Actor::Human,
                None,
            )
            .expect("snooze");
        let board = Board::load(store.connection()).expect("load");
        let snoozed = board.note(&root).expect("note");
        assert!((opacity_for(snoozed, 1_800_000_000_000) - SNOOZE_OPACITY).abs() < 0.001);
        assert_eq!(opacity_for(snoozed, 1_900_000_000_000), 1.0);
    }

    #[test]
    fn arrow_hit_test_finds_the_edge_between_two_notes() {
        let mut store = store("board-edge-hit");
        let (_, first) = board_and_root(&mut store);
        let second = add_note(&mut store, "second", None);
        let edge = store
            .apply(
                &[Command::Link {
                    from: first,
                    to: second,
                    kind: None,
                }],
                crate::command::Actor::Human,
                None,
            )
            .expect("link")
            .new_ids
            .edges[0]
            .clone();
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let camera = Camera::default();
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
        let edge_note = board.edge(&edge).expect("edge");
        let bezier = layout::edge_geometry(
            geometry.num(&edge_note.from).expect("from"),
            geometry.num(&edge_note.to).expect("to"),
            &geometry.layout.rects,
        )
        .expect("geometry");
        let points = edge_screen_points(&bezier, &camera, canvas);
        assert_eq!(
            hit_edge(
                &board,
                &geometry,
                &camera,
                canvas,
                cubic_point(&points, 0.5)
            ),
            Some(edge.clone())
        );
        assert_eq!(
            hit_edge(&board, &geometry, &camera, canvas, pos2(5.0, 5.0)),
            None
        );

        let mut view = BoardView::new();
        view.selected_edges = vec![edge.clone()];
        let (commands, notes) = view.delete_selection(&board);
        assert_eq!(notes, 0);
        assert!(matches!(
            commands.as_slice(),
            [Command::Unlink { edge_id }] if *edge_id == edge
        ));
        assert!(view.delete_selection(&board).0.is_empty());
    }

    #[test]
    fn deleting_a_container_and_its_child_emits_one_delete() {
        let mut store = store("board-delete-subtree");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        let other = add_note(&mut store, "other", None);
        let board = Board::load(store.connection()).expect("load");
        let mut view = BoardView::new();
        view.selected = vec![child.clone(), root.clone(), other.clone()];
        let (commands, notes) = view.delete_selection(&board);
        assert_eq!(notes, 2);
        assert!(matches!(
            commands.as_slice(),
            [Command::Delete { id: first }, Command::Delete { id: second }]
                if *first == root && *second == other
        ));
        assert!(view.selected.is_empty());
        store
            .apply(&commands, crate::command::Actor::Human, None)
            .expect("the batch applies without touching the child twice");
        let board = Board::load(store.connection()).expect("load");
        assert!(board.notes.is_empty());
    }

    #[test]
    fn toggle_done_completes_open_targets_or_reopens_all_done_ones() {
        let mut store = store("board-toggle-done");
        let (_, first) = board_and_root(&mut store);
        let second = add_note(&mut store, "second", Some(&first));
        store
            .apply(
                &[Command::Complete { id: second.clone() }],
                crate::command::Actor::Human,
                None,
            )
            .expect("complete");
        let board = Board::load(store.connection()).expect("load");
        let mixed = toggle_done_commands(&board, &[first.clone(), second.clone()]);
        assert!(matches!(mixed.as_slice(), [Command::Complete { id }] if *id == first));
        let done = toggle_done_commands(&board, std::slice::from_ref(&second));
        assert!(matches!(done.as_slice(), [Command::Reopen { id }] if *id == second));
        assert_eq!(child_progress(&board, &first), Some((1, 1)));
        assert_eq!(child_progress(&board, &second), None);
    }

    #[test]
    fn hide_done_keeps_a_done_container_with_open_children() {
        let mut store = store("board-hide-done");
        let (_, root) = board_and_root(&mut store);
        let child = add_note(&mut store, "child", Some(&root));
        store
            .apply(
                &[Command::Complete { id: root.clone() }],
                crate::command::Actor::Human,
                None,
            )
            .expect("complete");
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, true);
        assert!(geometry.world_rect(&root).is_some(), "it has an open child");
        assert!(geometry.world_rect(&child).is_some());
        let shown = Geometry::build(&board, 0, false);
        assert!(shown.world_rect(&root).is_some());
    }

    #[test]
    fn drop_zones_reorder_at_the_edges_and_nest_in_the_middle() {
        let mut store = store("board-drop-zones");
        let (_, first) = board_and_root(&mut store);
        let second = add_note(&mut store, "second", None);
        let third = add_note(&mut store, "third", None);
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rects = geometry.world_rects();
        let target = rects[&first];
        let dragged = vec![third.clone()];

        let left = pos2(target.left() + target.width() * 0.1, target.center().y);
        assert_eq!(
            plan_drop(&board, &geometry, &dragged, left, Vec2::ZERO),
            DropPlan::Place {
                parent: None,
                before: Some(first.clone()),
                marker: first.clone(),
                after: false,
            }
        );
        let right = pos2(target.left() + target.width() * 0.9, target.center().y);
        assert!(matches!(
            plan_drop(&board, &geometry, &dragged, right, Vec2::ZERO),
            DropPlan::Place { before: Some(ref before), after: true, .. } if *before == second
        ));
        assert_eq!(
            plan_drop(&board, &geometry, &dragged, target.center(), Vec2::ZERO),
            DropPlan::Nest {
                target: first.clone()
            }
        );
        assert!(matches!(
            plan_drop(
                &board,
                &geometry,
                &dragged,
                pos2(-500.0, -500.0),
                Vec2::ZERO
            ),
            DropPlan::Pin { .. }
        ));
    }

    #[test]
    fn a_multi_selection_drag_moves_every_selected_note() {
        let mut store = store("board-multi-drag");
        let (_, target) = board_and_root(&mut store);
        let a = add_note(&mut store, "a", None);
        let b = add_note(&mut store, "b", None);
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rects = geometry.world_rects();
        let mut view = BoardView::new();
        view.selected = vec![a.clone(), b.clone()];
        view.drag = Some(NoteDrag {
            id: a.clone(),
            grab: Vec2::ZERO,
            moved: true,
            reselect: false,
        });
        let commands = view.commit_note_drop(&board, &geometry, rects[&target].center());
        let moved: Vec<&str> = commands
            .iter()
            .filter_map(|command| match command {
                Command::SetParent {
                    id,
                    parent: Some(parent),
                    ..
                } if *parent == target => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(moved, vec![a.as_str(), b.as_str()]);
    }

    #[test]
    fn ungroup_lifts_children_into_the_containers_place_and_deletes_it() {
        let mut store = store("board-ungroup");
        let (_, container) = board_and_root(&mut store);
        let kid = add_note(&mut store, "kid", Some(&container));
        let board = Board::load(store.connection()).expect("load");
        let commands = ungroup_commands(&board, std::slice::from_ref(&container));
        assert!(matches!(
            commands.as_slice(),
            [
                Command::SetParent { id, parent: None, before: Some(before) },
                Command::Delete { id: deleted },
            ] if *id == kid && *before == container && *deleted == container
        ));
        store
            .apply(&commands, crate::command::Actor::Human, None)
            .expect("ungroup applies");
        let board = Board::load(store.connection()).expect("load");
        assert!(board.note(&container).is_none());
        assert_eq!(board.note(&kid).expect("kid").parent, None);
    }

    #[test]
    fn toggle_important_sets_all_or_clears_all() {
        let mut store = store("board-important");
        let (_, a) = board_and_root(&mut store);
        let b = add_note(&mut store, "b", None);
        let board = Board::load(store.connection()).expect("load");
        let set = toggle_important_commands(&board, &[a.clone(), b.clone()]);
        assert_eq!(set.len(), 2);
        store
            .apply(&set, crate::command::Actor::Human, None)
            .expect("apply");
        let board = Board::load(store.connection()).expect("load");
        let clear = toggle_important_commands(&board, &[a.clone(), b.clone()]);
        assert!(clear.iter().all(|command| matches!(
            command,
            Command::SetImportant {
                important: false,
                ..
            }
        )));
    }

    #[test]
    fn due_labels_are_relative_and_coloured_by_urgency() {
        let at = |local: &str| TimeSpec {
            local: local.to_owned(),
            tz: TZ.to_owned(),
        };
        // Sunday 2026-11-22 08:00 London.
        let now = at("2026-11-22T08:00:00").resolve().expect("now").utc_ms;
        let cases = [
            ("2026-11-22T16:00:00", "today 16:00", DueState::Today),
            ("2026-11-22T07:00:00", "today 07:00", DueState::Overdue),
            ("2026-11-23T09:00:00", "tomorrow 09:00", DueState::Later),
            ("2026-11-21T09:00:00", "yesterday 09:00", DueState::Overdue),
            ("2026-11-27T16:00:00", "Fri 16:00", DueState::Later),
            ("2026-12-25T09:00:00", "Fri 25 Dec", DueState::Later),
            ("2027-01-02T09:00:00", "Sat 2 Jan 2027", DueState::Later),
        ];
        for (local, label, state) in cases {
            assert_eq!(
                due_label(&at(local), now),
                Some((label.to_owned(), state)),
                "{local}"
            );
        }
    }

    #[test]
    fn pinned_note_stays_at_its_stored_position() {
        let mut store = store("board-pinned");
        let (_, root) = board_and_root(&mut store);
        store
            .apply(
                &[Command::Pin {
                    id: root.clone(),
                    x: 123.0,
                    y: 456.0,
                }],
                crate::command::Actor::Human,
                None,
            )
            .expect("pin");
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let rect = geometry.world_rect(&root).expect("rect");
        assert!((rect.min.x - 123.0).abs() < 0.01);
        assert!((rect.min.y - 456.0).abs() < 0.01);
    }

    #[test]
    fn note_under_pointer_is_found_and_empty_space_is_not() {
        let mut store = store("board-hit");
        let (_, root) = board_and_root(&mut store);
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let view = BoardView::new();
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
        let context = BoardContext {
            board: &board,
            now_utc_ms: 0,
            tz: TZ,
            hide_done: false,
            attachments_dir: std::path::Path::new("."),
        };
        let screen = geometry
            .screen_rect(&root, &view.camera, canvas)
            .expect("screen");
        assert_eq!(
            view.hit_note(&geometry, &context, screen.center(), canvas),
            Some(root)
        );
        assert_eq!(
            view.hit_note(&geometry, &context, pos2(2.0, 2.0), canvas),
            None
        );
    }

    #[test]
    fn model_and_layout_ids_map_both_ways() {
        let mut store = store("board-ids");
        let (_, root) = board_and_root(&mut store);
        let board = Board::load(store.connection()).expect("load");
        let geometry = Geometry::build(&board, 0, false);
        let number = geometry.num(&root).expect("number");
        assert_eq!(geometry.note_by_num[&number], root);
        assert_eq!(geometry.num_by_note.len(), board.notes.len());
    }

    #[test]
    fn snooze_helpers_produce_valid_local_times() {
        let now = 1_800_000_000_000;
        let spec = snooze_after(now, 60, TZ).expect("snooze");
        assert_eq!(spec.tz, TZ);
        assert!(spec.local.len() == 19);
        spec.resolve().expect("resolves");
        let tomorrow = snooze_tomorrow(now, TZ).expect("tomorrow");
        tomorrow.resolve().expect("resolves");
    }
}
