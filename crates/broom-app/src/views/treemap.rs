//! The whole-disk map: a responsive squarified treemap filled with a curated multi-color
//! randomized mosaic palette, adaptive 1/2-line tile labels, live hover feedback, and a floating
//! preview card for files & actions.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l, tilde};
use disk_core::model::{ReclaimItem, Report, Thing};
use disk_core::tree::{NodeID, ScanTree};

use crate::app_model::AppModel;
use crate::external_disk::ExternalDisk;
use crate::views::components::{
    glass_border_color, glass_modal_surface, glass_row_hover_bg, icon_px, recessed_well,
    tabular_div,
};

/// Curated 16-color modern desktop mosaic palette: balanced saturation and luminance so adjacent
/// treemap tiles pop cleanly without clashing in either light or dark mode.
const PALETTE: [u32; 16] = [
    0x3b82f6, // azure blue
    0x14b8a6, // vibrant teal
    0xf97316, // sunset orange
    0x8b5cf6, // vivid violet
    0x10b981, // emerald green
    0xf43f5e, // coral rose
    0x0ea5e9, // sky cerulean
    0xf59e0b, // warm amber
    0x6366f1, // indigo
    0xec4899, // magenta rose
    0x06b6d4, // ocean cyan
    0xd97745, // terracotta
    0xa855f7, // amethyst
    0x22c55e, // fresh green
    0x6474c8, // periwinkle
    0xe15b64, // warm crimson
];

/// One block of the map.
#[derive(Clone, Debug, PartialEq)]
pub struct TmRect {
    pub id: NodeID,
    pub rect: Bounds<Pixels>,
    pub depth: u8,
    pub name: String,
    pub size: u64,
    pub color: Rgba,
    pub drillable: bool,
}

pub struct TreemapView {
    pub model: Entity<AppModel>,
    /// An external disk; None is the startup disk.
    pub disk: Option<Entity<ExternalDisk>>,
    /// Drill-down as raw paths: node ids can go away when the disk changes.
    stack_paths: Vec<String>,
    rects: Vec<TmRect>,
    hovered: Option<TmRect>,
    /// The block whose preview is open: a file, or a folder the map doesn't go into.
    picked: Option<TmRect>,
    viewport: Size<Pixels>,
    /// Per-instance random seed so each session feels fresh while staying stable during hovers/resizes.
    palette_seed: u64,
    last_revision: u64,
}

impl TreemapView {
    pub fn new(
        model: Entity<AppModel>,
        disk: Option<Entity<ExternalDisk>>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        if let Some(d) = &disk {
            cx.observe(d, |_, _, cx| cx.notify()).detach();
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed_cafe);
        let mut v = TreemapView {
            model,
            disk,
            stack_paths: Vec::new(),
            rects: Vec::new(),
            hovered: None,
            picked: None,
            viewport: size(px(940.), px(580.)),
            palette_seed: seed,
            last_revision: u64::MAX,
        };
        v.relayout(cx);
        v
    }

    fn tree(&self, cx: &App) -> Option<std::sync::Arc<ScanTree>> {
        match &self.disk {
            Some(d) => d.read(cx).tree.clone(),
            None => self.model.read(cx).tree.clone(),
        }
    }

    fn things(&self, cx: &App) -> Vec<Thing> {
        match &self.disk {
            Some(d) => d.read(cx).things(),
            None => self.model.read(cx).things(),
        }
    }

    fn revision(&self, cx: &App) -> u64 {
        match &self.disk {
            Some(d) => d.read(cx).tree_revision,
            None => self.model.read(cx).tree_revision,
        }
    }

    fn start(&self, cx: &App) -> String {
        match &self.disk {
            Some(d) => d.read(cx).volume.path.clone(),
            None => disk_core::paths::home_dir(),
        }
    }

    fn resolve_stack(&mut self, tree: &ScanTree, cx: &App) -> Vec<NodeID> {
        let mut out: Vec<NodeID> = Vec::new();
        for p in &self.stack_paths {
            match tree.nearest(p) {
                Some((node, true)) if tree.is_dir(node) => out.push(node),
                _ => break,
            }
        }
        if out.is_empty() {
            out = tree
                .find(&self.start(cx))
                .map(|n| path_to(n, tree))
                .unwrap_or_else(|| tree.children(ScanTree::ROOT));
            self.stack_paths = out.iter().map(|&n| tree.raw_path(n)).collect();
        } else if out.len() < self.stack_paths.len() {
            self.stack_paths.truncate(out.len());
        }
        out
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree(cx) else {
            self.rects.clear();
            return;
        };
        let width = self.viewport.width.max(px(120.));
        let height = self.viewport.height.max(px(120.));
        let stack = self.resolve_stack(&tree, cx);
        let mut out = Vec::new();
        if let Some(top) = stack.last() {
            let bounds = Bounds::from_corners(
                point(px(2.), px(2.)),
                point(width - px(2.), height - px(2.)),
            );
            layout(&tree, *top, bounds, 0, self.palette_seed, None, &mut out);
        }
        self.hovered = self
            .hovered
            .take()
            .filter(|h| out.iter().any(|r| r.id == h.id));
        self.picked = self
            .picked
            .take()
            .filter(|p| out.iter().any(|r| r.id == p.id));
        self.rects = out;
        self.last_revision = self.revision(cx);
    }

    fn add_to_clean_up(&self, item: &ReclaimItem, cx: &mut Context<Self>) {
        let disk = self.disk.clone();
        let id = item.id.clone();
        self.model.update(cx, |m, cx| {
            m.set_selected(&[id], true, cx);
            m.confirm_clean_up(disk, Some(item.id.clone()), cx);
        });
    }

    fn found(&self, path: &str, things: &[Thing]) -> Vec<(Thing, ReclaimItem)> {
        Report::items_at(path, things)
    }

    fn preview_card(
        &self,
        r: &TmRect,
        tree: &ScanTree,
        things: &[Thing],
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = tree.path(r.id);
        let found = self.found(&path, things);
        let unlisted = l(
            "这一项没有在这几类里列出，可以在访达里处理",
            "Not in any list here; you can handle it in Finder",
        );
        let reason = match found.len() {
            0 => unlisted,
            1 => {
                let i = &found[0].1;
                format!(
                    "{}{}",
                    i.reason,
                    i.restore
                        .as_ref()
                        .map(|r| format!("{}{r}", l(" · 恢复：", " · restore: ")))
                        .unwrap_or_default()
                )
            }
            _ => l(
                &format!("这里包含 {} 项可清理内容", found.len()),
                &format!("Contains {} reclaimable items", found.len()),
            ),
        };
        let mut actions: Vec<AnyElement> = Vec::new();
        if !demo {
            let reveal_path = path.clone();
            actions.push(
                Button::new("reveal")
                    .outline()
                    .small()
                    .icon(IconName::FolderOpen)
                    .label(l("在访达中显示", "Show in Finder"))
                    .on_click(move |_, _, _| {
                        crate::platform::reveal_in_finder(&reveal_path);
                    })
                    .into_any_element(),
            );
        }
        if found.len() == 1 {
            let item = found[0].1.clone();
            let title = if item.label == r.name {
                l("加入清理…", "Add to Clean Up…")
            } else {
                l(
                    &format!("加入清理：{}…", item.label),
                    &format!("Add to Clean Up: {}…", item.label),
                )
            };
            actions.push(
                Button::new("add-single")
                    .primary()
                    .small()
                    .rounded(px(999.))
                    .label(title)
                    .on_click(cx.listener(move |this, _, _, cx| this.add_to_clean_up(&item, cx)))
                    .into_any_element(),
            );
        } else if found.len() > 1 {
            for (_, i) in found.iter().take(3) {
                let item = i.clone();
                actions.push(
                    Button::new(ElementId::Name(format!("add-{}", item.id).into()))
                        .primary()
                        .small()
                        .label(item.label.clone())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.add_to_clean_up(&item, cx)),
                        )
                        .into_any_element(),
                );
            }
        }

        glass_modal_surface(cx)
            .id("treemap-preview-card")
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_start()
            .gap_3()
            .p_4()
            .w(px(560.))
            .max_w_full()
            .rounded(px(crate::views::components::RADIUS_MODAL))
            .child(
                div()
                    .mt(px(4.))
                    .size(px(10.))
                    .rounded_full()
                    .bg(r.color)
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(r.name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .flex_shrink_0()
                                    .child(fmt_bytes(r.size)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(tilde(&path)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(reason),
                    )
                    .child(div().flex().flex_wrap().gap_2().pt_2().children(actions)),
            )
            .child(
                Button::new("close-preview")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picked = None;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

fn path_to(node: NodeID, tree: &ScanTree) -> Vec<NodeID> {
    let mut out = vec![node];
    let mut cur = node;
    while let Some(p) = tree.parent(cur) {
        if p == ScanTree::ROOT {
            break;
        }
        out.insert(0, p);
        cur = p;
    }
    out
}

/// Squarified treemap (Bruls, Huizing, van Wijk).
fn squarify(values: &[f64], r: Bounds<Pixels>) -> Vec<Bounds<Pixels>> {
    let mut out = vec![Bounds::default(); values.len()];
    let total: f64 = values.iter().sum();
    let w = (r.size.width.as_f32() as f64).max(0.0);
    let h = (r.size.height.as_f32() as f64).max(0.0);
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return out;
    }
    let scale = w * h / total;
    let areas: Vec<f64> = values.iter().map(|v| v * scale).collect();
    let (mut x, mut y, mut rw, mut rh) =
        (r.origin.x.as_f32() as f64, r.origin.y.as_f32() as f64, w, h);
    let mut i = 0;
    let ratio = |row: &[f64], sum: f64, short: f64| -> f64 {
        let Some(mx) = row.iter().copied().reduce(f64::max) else {
            return f64::INFINITY;
        };
        let Some(mn) = row.iter().copied().reduce(f64::min) else {
            return f64::INFINITY;
        };
        if sum <= 0.0 || mn <= 0.0 {
            return f64::INFINITY;
        }
        let s2 = sum * sum;
        let w2 = short * short;
        f64::max(w2 * mx / s2, s2 / (w2 * mn))
    };
    while i < areas.len() {
        let short = rh.min(rw);
        let mut j = i + 1;
        let mut sum = areas[i];
        let mut worst = ratio(&areas[i..i + 1], sum, short);
        while j < areas.len() {
            let w = ratio(&areas[i..=j], sum + areas[j], short);
            if w > worst {
                break;
            }
            worst = w;
            sum += areas[j];
            j += 1;
        }
        if rw >= rh {
            let cw = sum / rh;
            let mut cy = y;
            for k in i..j {
                let ch = areas[k] / cw;
                out[k] = Bounds::from_corners(
                    point(px(x as f32), px(cy as f32)),
                    point(px((x + cw) as f32), px((cy + ch) as f32)),
                );
                cy += ch;
            }
            x += cw;
            rw -= cw;
        } else {
            let ch = sum / rw;
            let mut cx = x;
            for k in i..j {
                let cwid = areas[k] / ch;
                out[k] = Bounds::from_corners(
                    point(px(cx as f32), px(y as f32)),
                    point(px((cx + cwid) as f32), px((y + ch) as f32)),
                );
                cx += cwid;
            }
            y += ch;
            rh -= ch;
        }
        i = j;
    }
    out
}

/// Deterministic seeded hash (SplitMix64) so each tile gets a lively pseudo-random palette slot
/// that stays rock-steady across hovers and resizes, while avoiding matching its immediate sibling.
fn pick_palette_index(
    name: &str,
    node_id: NodeID,
    seed: u64,
    prev_slot: Option<usize>,
    avoid_slot: Option<usize>,
) -> usize {
    let mut h = seed ^ (node_id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 31;
    }
    let mut slot = (h as usize) % PALETTE.len();
    for _ in 0..PALETTE.len() {
        if Some(slot) != prev_slot && Some(slot) != avoid_slot {
            break;
        }
        slot = (slot + 5) % PALETTE.len();
    }
    slot
}

fn layout(
    tree: &ScanTree,
    node: NodeID,
    rect: Bounds<Pixels>,
    depth: u8,
    seed: u64,
    parent_slot: Option<usize>,
    out: &mut Vec<TmRect>,
) {
    let mut kids: Vec<NodeID> = tree
        .sorted_children(node)
        .into_iter()
        .filter(|&k| tree.size(k) > 0)
        .collect();
    let total: f64 = kids.iter().map(|&k| tree.size(k) as f64).sum();
    if total <= 0.0 {
        return;
    }
    let mut acc = 0.0;
    let mut keep = 0;
    for &k in &kids {
        acc += tree.size(k) as f64;
        keep += 1;
        if acc / total > 0.995 || keep >= 60 {
            break;
        }
    }
    kids.truncate(keep);
    let values: Vec<f64> = kids.iter().map(|&k| tree.size(k) as f64).collect();
    let frames = squarify(&values, rect);
    let mut prev_slot: Option<usize> = None;
    for (&k, f) in kids.iter().zip(&frames) {
        if f.size.width < px(4.) || f.size.height < px(4.) {
            continue;
        }
        let n = tree.node(k);
        let is_dir = n.flags() & disk_core::fastscan::F_DIR != 0;
        let drillable = is_dir
            && n.flags() & disk_core::fastscan::F_COLLAPSED == 0
            && n.first_child() != disk_core::fastscan::NONE;
        let inset = if depth == 0 { px(3.) } else { px(2.) };
        if f.size.width <= inset * 2. || f.size.height <= inset * 2. {
            continue;
        }
        let r = Bounds::from_corners(
            point(f.origin.x + inset, f.origin.y + inset),
            point(
                f.origin.x + f.size.width - inset,
                f.origin.y + f.size.height - inset,
            ),
        );
        let name = tree.name(k).to_string();
        let slot = pick_palette_index(&name, k, seed, prev_slot, parent_slot);
        prev_slot = Some(slot);
        let color = rgb(PALETTE[slot]);
        out.push(TmRect {
            id: k,
            rect: r,
            depth,
            name,
            size: tree.size(k),
            color,
            drillable,
        });
        if depth == 0 && drillable && r.size.width > px(82.) && r.size.height > px(56.) {
            let inner = Bounds::from_corners(
                point(r.origin.x + px(5.), r.origin.y + px(25.)),
                point(
                    r.origin.x + r.size.width - px(5.),
                    r.origin.y + r.size.height - px(5.),
                ),
            );
            layout(tree, k, inner, 1, seed, Some(slot), out);
        }
    }
}

impl Render for TreemapView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.last_revision != self.revision(cx) {
            self.relayout(cx);
        }
        let tree = self.tree(cx);
        let Some(tree) = tree else {
            let busy = self.model.read(cx).is_busy()
                || self.disk.as_ref().is_some_and(|d| d.read(cx).is_busy());
            let disk = self.disk.clone();
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(icon_px(
                    IconName::LayoutGrid,
                    px(32.),
                    cx.theme().muted_foreground.opacity(0.6),
                ))
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(
                    if disk.is_some() {
                        l("还没扫描这块盘", "This disk hasn't been scanned")
                    } else {
                        l("索引需要更新", "The index needs a refresh")
                    },
                ))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(l(
                            "重新扫描一下就能看到最新的全盘地图。",
                            "Rescan to see the current disk map.",
                        )),
                )
                .child(
                    Button::new("tm-rescan")
                        .primary()
                        .small()
                        .label(l("重新扫描", "Rescan"))
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = &disk {
                                let d = d.clone();
                                this.model.update(cx, |m, cx| m.scan_external(&d, true, cx));
                            } else {
                                this.model.update(cx, |m, cx| m.rescan(cx));
                            }
                        })),
                );
        };

        let demo = self.model.read(cx).is_demo();
        let stack = self.resolve_stack(&tree, cx);
        let rects = self.rects.clone();
        let hovered = self.hovered.clone();
        let picked = self.picked.clone();
        let top_size = stack
            .last()
            .map(|&n| fmt_bytes(tree.size(n)))
            .unwrap_or_default();
        let crumbs: Vec<String> = stack.iter().map(|&n| tree.name(n).to_string()).collect();

        // Invisible bounds probe so resizing the window or collapsing the sidebar re-layouts the treemap.
        let view_handle = cx.entity().downgrade();
        let prev_viewport = self.viewport;
        let bounds_probe = canvas(
            move |bounds, window, cx| {
                let dw = (bounds.size.width - prev_viewport.width).abs();
                let dh = (bounds.size.height - prev_viewport.height).abs();
                if bounds.size.width > px(80.)
                    && bounds.size.height > px(80.)
                    && (dw > px(2.) || dh > px(2.))
                {
                    let new_size = bounds.size;
                    let view = view_handle.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.viewport = new_size;
                            this.relayout(cx);
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .size_full();

        let dark = cx.theme().mode.is_dark();
        let blocks: Vec<AnyElement> = rects
            .iter()
            .map(|r| {
                let is_hover = hovered.as_ref().is_some_and(|h| h.id == r.id);
                let is_picked = picked.as_ref().is_some_and(|p| p.id == r.id);
                let radius = if r.depth == 0 { px(9.) } else { px(6.) };

                let (top_alpha, bot_alpha, border_alpha) = match (r.depth, is_hover) {
                    // Depth-0 container frame: soft neutral-tinted wrapper so vibrant inner blocks shine.
                    (0, false) => {
                        if dark {
                            (0.16, 0.11, 0.30)
                        } else {
                            (0.11, 0.07, 0.24)
                        }
                    }
                    (0, true) => {
                        if dark {
                            (0.26, 0.18, 0.50)
                        } else {
                            (0.19, 0.13, 0.42)
                        }
                    }
                    // Depth-1 tile: crisp luminous tonal gradient.
                    (_, false) => {
                        if dark {
                            (0.76, 0.60, 0.42)
                        } else {
                            (0.80, 0.66, 0.35)
                        }
                    }
                    (_, true) => {
                        if dark {
                            (0.92, 0.78, 0.78)
                        } else {
                            (0.94, 0.82, 0.70)
                        }
                    }
                };

                let bg_fill = linear_gradient(
                    155.,
                    linear_color_stop(r.color.opacity(top_alpha), 0.),
                    linear_color_stop(r.color.opacity(bot_alpha), 1.),
                );

                let label_color: Hsla = if r.depth == 0 {
                    cx.theme().foreground
                } else {
                    white()
                };
                let size_color: Hsla = if r.depth == 0 {
                    cx.theme().muted_foreground
                } else {
                    white().opacity(0.86)
                };

                let rect_hover = r.clone();
                let rect_click = r.clone();
                let tree_click = tree.clone();
                let show_two_line =
                    r.depth > 0 && r.rect.size.width > px(110.) && r.rect.size.height > px(44.);
                let show_inline =
                    !show_two_line && r.rect.size.width > px(54.) && r.rect.size.height > px(20.);

                div()
                    .id(ElementId::Name(format!("tm-r-{}", r.id).into()))
                    .absolute()
                    .left(r.rect.origin.x)
                    .top(r.rect.origin.y)
                    .w(r.rect.size.width)
                    .h(r.rect.size.height)
                    .rounded(radius)
                    .bg(bg_fill)
                    .when(is_picked, |d| {
                        d.border_2().border_color(cx.theme().foreground)
                    })
                    .when(!is_picked, |d| {
                        d.border_1().border_color(r.color.opacity(border_alpha))
                    })
                    .cursor_pointer()
                    .overflow_hidden()
                    .on_hover(cx.listener(move |this, active, _, cx| {
                        if *active {
                            this.hovered = Some(rect_hover.clone());
                        } else if this.hovered.as_ref().is_some_and(|h| h.id == rect_hover.id) {
                            this.hovered = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if rect_click.drillable {
                            this.picked = None;
                            this.hovered = None;
                            this.stack_paths = path_to(rect_click.id, &tree_click)
                                .into_iter()
                                .map(|n| tree_click.raw_path(n))
                                .collect();
                            this.relayout(cx);
                        } else if this.picked.as_ref().is_some_and(|p| p.id == rect_click.id) {
                            this.picked = None;
                        } else {
                            this.picked = Some(rect_click.clone());
                        }
                        cx.notify();
                    }))
                    .when(show_two_line, |d| {
                        d.child(
                            div()
                                .px(px(8.))
                                .pt(px(6.))
                                .w_full()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(label_color)
                                        .truncate()
                                        .child(r.name.clone()),
                                )
                                .child(
                                    tabular_div()
                                        .text_size(px(11.))
                                        .line_height(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(size_color)
                                        .truncate()
                                        .child(fmt_bytes(r.size)),
                                ),
                        )
                    })
                    .when(show_inline, |d| {
                        d.child(
                            div()
                                .px(px(7.))
                                .pt(if r.depth == 0 { px(4.) } else { px(3.) })
                                .w_full()
                                .overflow_hidden()
                                .flex()
                                .items_baseline()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(if r.depth == 0 { px(11.5) } else { px(11.) })
                                        .line_height(px(15.))
                                        .font_weight(if r.depth == 0 {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(label_color)
                                        .truncate()
                                        .child(r.name.clone()),
                                )
                                .child(
                                    tabular_div()
                                        .text_size(px(10.5))
                                        .line_height(px(14.))
                                        .text_color(size_color)
                                        .flex_shrink_0()
                                        .child(fmt_bytes(r.size)),
                                ),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let preview = picked.as_ref().map(|p| {
            let things = self.things(cx);
            self.preview_card(p, &tree, &things, demo, cx)
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            // Breadcrumb bar.
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(20.))
                    .py(px(10.))
                    .child(icon_px(
                        IconName::HardDrive,
                        px(14.),
                        cx.theme().muted_foreground,
                    ))
                    .children(crumbs.iter().enumerate().flat_map(|(i, c)| {
                        let crumb = c.clone();
                        let total = crumbs.len();
                        let is_last = i == total - 1;
                        let mut out: Vec<AnyElement> = Vec::new();
                        if i > 0 {
                            out.push(
                                icon_px(
                                    IconName::ChevronRight,
                                    px(13.),
                                    cx.theme().muted_foreground.opacity(0.6),
                                )
                                .into_any_element(),
                            );
                        }
                        let label = if i == 0 {
                            self.disk
                                .as_ref()
                                .map(|d| d.read(cx).volume.name.clone())
                                .unwrap_or_else(|| l("磁盘", "Disk"))
                        } else {
                            crumb
                        };
                        let crumb_hover = glass_row_hover_bg(cx);
                        out.push(
                            div()
                                .id(ElementId::Name(format!("crumb-{i}").into()))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .text_size(px(13.))
                                .cursor_pointer()
                                .font_weight(if is_last {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_last {
                                    cx.theme().foreground
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .hover(move |d| d.bg(crumb_hover))
                                .child(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stack_paths.truncate(i + 1);
                                    this.picked = None;
                                    this.hovered = None;
                                    this.relayout(cx);
                                    cx.notify();
                                }))
                                .into_any_element(),
                        );
                        out
                    }))
                    .child(
                        div()
                            .ml_auto()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(top_size),
                    ),
            )
            // Responsive treemap area + floating preview card.
            .child(
                recessed_well(cx)
                    .id("treemap-canvas-host")
                    .flex_1()
                    .min_h_0()
                    .mx(px(16.))
                    .mb(px(10.))
                    .relative()
                    .overflow_hidden()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.picked.is_some() {
                            this.picked = None;
                            cx.notify();
                        }
                    }))
                    .child(bounds_probe)
                    .children(blocks)
                    .when_some(preview, |d, pv| {
                        d.child(
                            div()
                                .absolute()
                                .bottom(px(14.))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .px_4()
                                .child(pv),
                        )
                    }),
            )
            // Bottom status bar.
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(20.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(glass_border_color(cx))
                    .when_some(hovered.as_ref(), |d, h| {
                        d.child(
                            div()
                                .size(px(8.))
                                .rounded_full()
                                .bg(h.color)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(h.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(tilde(&tree.path(h.id))),
                        )
                        .child(
                            tabular_div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .flex_shrink_0()
                                .child(fmt_bytes(h.size)),
                        )
                    })
                    .when(hovered.is_none(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(l(
                                    "点文件夹钻进去，点文件看预览并加入清理；上方路径可以返回。",
                                    "Click a folder to drill in, or a file to preview and add to Clean Up; click the path above to go back.",
                                )),
                        )
                    }),
            )
    }
}
