//! Tabs, and two folders side by side.
//!
//! The window works on one side at a time, whose state is in the window itself. The other side waits in `Window::other`,
//! and is exchanged with it to be drawn or to get a turn. Tabs that aren't open only remember where they were.

use super::*;

/// What each side has for itself.
pub(super) struct Side {
    text: String,
    is_space: bool,
    place: Option<PathBuf>,
    asked: Wanted,
    asked_at: Instant,
    folder_order: Order,
    search_order: Order,
    filter: Filter,
    browser: Browser,
    answer: Option<Answer>,
    folder: Option<Answer>,
    selection: Selection,
    seek: Option<Seek>,
    open_best: bool,
    is_resorted: bool,
    reveal: Option<Option<Align>>,
    page: usize,
    across: usize,
    scroll_to: Option<f32>,
    scroll: f32,
    back: Vec<Spot>,
    forward: Vec<Spot>,
}

impl Side {
    fn new(archives: Arc<Archives>, sizes: Source, ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        let browser = Browser::with(archives, Some(sizes), move || ctx.request_repaint());
        browser.sort(Order::new(By::Name, false));
        Self {
            text: String::new(),
            is_space: false,
            place: None,
            asked: Wanted::default(),
            asked_at: Instant::now(),
            folder_order: Order::new(By::Name, false),
            search_order: Order::default(),
            filter: Filter::default(),
            browser,
            answer: None,
            folder: None,
            selection: Selection::default(),
            seek: None,
            open_best: false,
            is_resorted: false,
            reveal: None,
            page: 1,
            across: 1,
            scroll_to: None,
            scroll: 0.0,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    pub(super) fn place(&self) -> Option<&Path> {
        self.place.as_deref()
    }

    pub(super) fn may_be_inside(&self) -> bool {
        match &self.folder {
            Some(folder) => folder.inside.is_some(),
            None => self.place.as_deref().is_some_and(inside::may_be_inside),
        }
    }
}

/// Enough to open a side again.
#[derive(Clone, Default)]
pub(super) struct Kept {
    spot: Spot,
    back: Vec<Spot>,
    forward: Vec<Spot>,
    folder_order: Order,
}

impl Kept {
    fn at(place: Option<PathBuf>, folder_order: Order) -> Self {
        let spot = Spot { wanted: Wanted { place, ..Wanted::default() }, ..Spot::default() };
        Self { spot, folder_order, ..Self::default() }
    }
}

/// That of the open tab is only up to date once another one is opened.
#[derive(Default)]
pub(super) struct Tab {
    active: Kept,
    other: Option<Kept>,
    is_right: bool,
}

/// Something in a path that was renamed or moved.
pub(super) fn follow_spots<'a>(spots: impl Iterator<Item = &'a mut Spot>, ways: &[(PathBuf, PathBuf)]) {
    for spot in spots {
        for path in [&mut spot.wanted.place, &mut spot.selected].into_iter().flatten() {
            *path = follow_all(path, ways).unwrap_or_else(|| std::mem::take(path));
        }
    }
}

/// Where something is after these got other names one after the other, if that made a difference.
pub(super) fn follow_all(path: &Path, ways: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    ways.iter().fold(None, |now, (from, to)| moved(now.as_deref().unwrap_or(path), from, to).or(now))
}

impl Window {
    /// Gives the other side its turn, or takes it back.
    pub(super) fn exchange(&mut self) {
        let Some(mut other) = self.other.take() else { return };
        macro_rules! swap {
            ($($field:ident)*) => { $(std::mem::swap(&mut self.$field, &mut other.$field);)* };
        }
        swap!(text is_space place asked asked_at folder_order search_order filter browser answer folder selection seek open_best
            is_resorted reveal page across scroll_to scroll back forward);
        self.other = Some(other);
        self.is_right = !self.is_right;
        self.is_quiet = !self.is_quiet;
    }

    /// Does something with the other side, if there is one, and comes back.
    pub(super) fn with_other(&mut self, what: impl FnOnce(&mut Self)) {
        if self.other.is_some() {
            self.exchange();
            what(self);
            self.exchange();
        }
    }

    /// The side that was exchanged stays.
    fn settle_here(&mut self) {
        self.is_quiet = false;
        self.naming = None;
        self.hint = None;
        self.is_typing = false;
        self.leave_text(&self.ctx.clone());
        self.send_search();
        self.ctx.request_repaint();
    }

    pub(super) fn go_to_other_side(&mut self) {
        if self.other.is_some() {
            self.exchange();
            self.settle_here();
        }
    }

    pub(super) fn split(&mut self) {
        if self.other.take().is_some() {
            self.is_right = false;
            return;
        }
        // The new one begins in the same folder, and the old one stays where it was.
        let kept = Kept::at(self.place.clone(), self.folder_order);
        self.other = Some(Side::new(self.archives.clone(), self.source.clone(), &self.ctx));
        self.with_other(|window| window.restore(kept));
    }

    fn keep(&self) -> Kept {
        let (back, forward) = (self.back.clone(), self.forward.clone());
        Kept { spot: self.spot(), back, forward, folder_order: self.folder_order }
    }

    fn restore(&mut self, kept: Kept) {
        (self.back, self.forward) = (kept.back, kept.forward);
        if self.folder_order != kept.folder_order {
            self.folder_order = kept.folder_order;
            self.browser.sort(kept.folder_order);
        }
        self.go(kept.spot);
        if !self.is_quiet {
            // Also if the text is the same as in the tab before, because that one's results are gone.
            self.send_search();
        }
    }

    fn store(&mut self) {
        let mut tab = Tab { active: self.keep(), other: None, is_right: self.is_right };
        self.with_other(|window| tab.other = Some(window.keep()));
        self.tabs[self.tab] = tab;
    }

    fn load(&mut self, at: usize) {
        self.tab = at;
        let Tab { active, other, is_right } = std::mem::take(&mut self.tabs[at]);
        self.hint = None;
        self.restore(active);
        match other {
            Some(kept) => {
                if self.other.is_none() {
                    self.other = Some(Side::new(self.archives.clone(), self.source.clone(), &self.ctx));
                }
                self.with_other(|window| window.restore(kept));
            }
            None => self.other = None,
        }
        self.is_right = is_right;
        self.leave_text(&self.ctx.clone());
        self.ctx.request_repaint();
    }

    pub fn new_tab(&mut self, place: Option<PathBuf>) {
        self.store();
        let active = Kept::at(place, self.folder_order);
        self.tabs.insert(self.tab + 1, Tab { active, ..Tab::default() });
        self.load(self.tab + 1);
    }

    pub(super) fn select_tab(&mut self, at: usize) {
        if at != self.tab && at < self.tabs.len() {
            self.store();
            self.load(at);
        }
    }

    /// A tab that shows Home.
    pub(super) fn home_tab(&self) -> Option<usize> {
        let is_home = |tab: &Tab| tab.active.spot.wanted.place.is_none();
        (0..self.tabs.len()).find(|at| *at != self.tab && is_home(&self.tabs[*at]))
    }

    pub(super) fn close_tab(&mut self, at: usize) {
        if self.tabs.len() < 2 {
            return;
        }
        self.tabs.remove(at);
        match at.cmp(&self.tab) {
            std::cmp::Ordering::Less => self.tab -= 1,
            std::cmp::Ordering::Equal => self.load(at.min(self.tabs.len() - 1)),
            std::cmp::Ordering::Greater => {}
        }
    }

    /// The number of tabs, and which one is open.
    pub fn tabs(&self) -> (usize, usize) {
        (self.tabs.len(), self.tab)
    }

    /// The folder on the side where the keys don't go, if there are two.
    pub fn other_place(&self) -> Option<Option<&Path>> {
        self.other.as_ref().map(Side::place)
    }

    /// Lists both sides again, without waiting for the next look.
    pub(super) fn refresh(&mut self) {
        self.browser.open(self.place.clone());
        if let Some(other) = &self.other {
            other.browser.open(other.place.clone());
        }
        if self.asked.is_space() && !self.is_quiet {
            self.send_search();
        }
    }

    /// For what isn't on this side.
    pub(super) fn follow_elsewhere(&mut self, ways: &[(PathBuf, PathBuf)]) {
        for kept in self.tabs.iter_mut().flat_map(|tab| [Some(&mut tab.active), tab.other.as_mut()]).flatten() {
            let spots = kept.back.iter_mut().chain(&mut kept.forward).chain([&mut kept.spot]);
            follow_spots(spots, ways);
        }
        self.with_other(|window| {
            follow_spots(window.back.iter_mut().chain(&mut window.forward), ways);
            if window.place.as_deref().is_some_and(|place| follow_all(place, ways).is_some()) {
                let mut spot = window.spot();
                follow_spots([&mut spot].into_iter(), ways);
                window.go(spot);
            } else {
                window.browser.open(window.place.clone());
            }
        });
    }

    pub(super) fn tab_row(&mut self, ui: &mut Ui) {
        if self.tabs.len() < 2 {
            return;
        }
        let colors = palette(ui);
        let (mut selected, mut closed, mut added) = (None, None, false);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let count = self.tabs.len();
            let width = ((ui.available_width() - 40.0) / count as f32 - 4.0).clamp(48.0, 200.0);
            for (at, tab) in self.tabs.iter().enumerate() {
                let is_open = at == self.tab;
                let wanted = if is_open { &self.asked } else { &tab.active.spot.wanted };
                let name = match &wanted.place {
                    _ if wanted.is_search() => format!("“{}”", wanted.text.trim()),
                    Some(place) => short_name(place),
                    None => folder::TOP.into(),
                };
                let (place, response) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());
                response.widget_info(|| WidgetInfo::selected(egui::Role::Tab, true, is_open, &name));
                if is_open || response.hovered() {
                    ui.painter().rect_filled(place, 8.0, if is_open { colors.selected } else { colors.hover });
                }
                if response.has_focus() {
                    draw_focus(ui, place);
                }
                let color = if is_open { colors.ink } else { colors.muted };
                line(ui, place, (place.left() + 12.0, place.right() - 28.0), name.clone(), color, false);
                if response.clicked() {
                    response.surrender_focus();
                    selected = Some(at);
                } else if response.middle_clicked() {
                    closed = Some(at);
                }
                let cross = Rect::from_center_size(pos2(place.right() - 16.0, place.center().y), vec2(20.0, 20.0));
                let close = ui.interact(cross, response.id.with("close"), Sense::click());
                close.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, format!("Close {name}")));
                if close.hovered() {
                    ui.painter().rect_filled(cross, 6.0, colors.line);
                }
                if close.has_focus() {
                    draw_focus(ui, cross);
                }
                icons::draw(ui.painter(), cross.center(), 14.0, Icon::Close, colors.muted, Color32::TRANSPARENT);
                if close.on_hover_text("Close (Ctrl+W)").clicked() {
                    closed = Some(at);
                }
            }
            added = icon_button(ui, Icon::Plus, 32.0, true, "New tab", "Ctrl+T");
        });
        ui.add_space(6.0);
        if let Some(at) = closed {
            self.close_tab(at);
        } else if let Some(at) = selected {
            self.select_tab(at);
        } else if added {
            self.new_tab(self.place.clone());
        }
    }

    /// The files, on one side or on both.
    pub(super) fn sides(&mut self, ui: &mut Ui) {
        if self.other.is_none() {
            self.list_and_map(ui);
            return;
        }
        let colors = palette(ui);
        let space = ui.max_rect();
        let middle = space.center().x;
        ui.painter().vline(middle, space.y_range(), egui::Stroke::new(1.0, colors.line));
        for is_right in [false, true] {
            let is_active = is_right == self.is_right;
            if !is_active {
                self.exchange();
            }
            let range = if is_right { middle + 8.0..=space.right() } else { space.left()..=middle - 8.0 };
            let place = Rect::from_x_y_ranges(range, space.y_range());
            ui.scope_builder(egui::UiBuilder::new().max_rect(place).id_salt(("side", is_right)), |ui| {
                ui.set_clip_rect(place.expand(2.0).intersect(ui.clip_rect()));
                let (head, _) = ui.allocate_exact_size(vec2(place.width(), 30.0), Sense::hover());
                let name = self.place.as_deref().map_or(folder::TOP.into(), short_name);
                let color = if is_active { colors.accent } else { colors.muted };
                line(ui, head, (head.left() + GAP, head.right() - GAP), name, color, false);
                if is_active {
                    ui.painter().hline(head.x_range(), head.bottom() - 1.0, egui::Stroke::new(2.0, colors.accent));
                }
                self.list_and_map(ui);
            });
            if is_active {
                continue;
            }
            // Any button of the mouse, also next to the files.
            let is_pressed = ui.input(|input| {
                input.pointer.any_pressed() && input.pointer.interact_pos().is_some_and(|at| place.contains(at))
            });
            if is_pressed && !self.is_asking() && !egui::Popup::is_any_open(ui.ctx()) {
                self.settle_here();
            } else {
                self.exchange();
            }
        }
    }
}
