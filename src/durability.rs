//! Worn armour, a draggable horizontal row: 0.5.18.
//!
//! Helmet, chestplate, leggings and boots sit in four cells that default to
//! the left of the hotbar at the hotbar's height. Each cell shows the item's
//! real icon with a vanilla-style durability bar beneath it and the remaining
//! durability as a percentage above it: green while the piece has most of its
//! life, yellow as it wears down and red when it is nearly gone.
//!
//! The whole row can be dragged with a finger or the mouse: press inside it
//! and move. On release the spot is saved as screen fractions in
//! `config/hud/durability_pos.txt`, so it survives a restart and a resolution
//! or GUI-scale change, and it is always clamped inside the screen.
//!
//! Empty armour slots draw nothing; the four cells stay in place so a missing
//! piece never shifts its neighbours. Like the target panel, the row is drawn
//! only over the world: an open screen covers it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use mod_api::{
    ClientHost, ConfigPath, EquipmentSlot, Flow, GuiRenderPostEvent, MouseButtonPreEvent,
    TouchInputEvent,
};

/// One armour cell, the same 20 GUI pixels as a hotbar slot.
const CELL: f32 = 20.0;
/// The item icon inside a cell.
const ICON: f32 = 16.0;
/// Screen pixels between the default row and the hotbar area (leaves the
/// vanilla offhand slot beside the hotbar clear).
const HOTBAR_GAP: f32 = 24.0;
/// Width of the vanilla hotbar.
const HOTBAR_W: f32 = 182.0;
/// Height of the vanilla hotbar.
const HOTBAR_H: f32 = 22.0;
/// The percentage text sits this far above the icon's top edge.
const TEXT_GAP: f32 = 9.0;
/// The durability bar under the icon: inset and size.
const BAR_INSET: f32 = 1.0;
const BAR_H: f32 = 2.0;
const BAR_Y: f32 = 14.0;
/// Full draggable widget size: four cells wide, percentage row through bar.
const ROW_W: f32 = CELL * ARMOUR_COUNT;
const WIDGET_H: f32 = TEXT_GAP + BAR_Y + BAR_H;
/// Keep the whole widget at least this far inside the GUI.
const EDGE: f32 = 2.0;

const ARMOUR_COUNT: f32 = 4.0;

/// The colours of the remaining durability percentage and bar.
const PLENTY: u32 = 0xFF3C_E03C;
const WEARING: u32 = 0xFFFF_D23C;
const SPENT: u32 = 0xFFFF_3C3C;
/// Outline shown only while the row is being dragged.
const DRAG_EDGE: u32 = 0xFFFF_D23C;

/// Helmet, chestplate, leggings, boots, left to right.
const ARMOUR: [EquipmentSlot; 4] = [
    EquipmentSlot::Head,
    EquipmentSlot::Chest,
    EquipmentSlot::Legs,
    EquipmentSlot::Feet,
];

/// Normalised top-left anchor in `config/hud/durability_pos.txt`, or None for
/// the default spot beside the hotbar.
const UI_PATH: &str = "hud/durability_pos.txt";
static ANCHOR: Mutex<Option<[f32; 2]>> = Mutex::new(None);
static LOADED: AtomicBool = AtomicBool::new(false);

/// Mouse drags have no movement hook, so the cursor is polled every tick.
const MOUSE_ID: u64 = u64::MAX;
const DRAG_SLOP: f32 = 4.0;
const STALE_MS: u64 = 20_000;

#[derive(Clone, Copy)]
struct Grab {
    /// Finger id from touch, or `MOUSE_ID` for the desktop mouse.
    id: u64,
    /// Where the press began, in GUI pixels.
    start: [f32; 2],
    /// Widget top-left when the press began.
    origin: [f32; 2],
    /// Press time in milliseconds, for the stale-grab guard.
    t0: u64,
    /// Current pointer position, updated by touch moves or the tick poll.
    cur: [f32; 2],
}
static GRAB: Mutex<Option<Grab>> = Mutex::new(None);
/// GUI size as last seen by the render hook.
static GUI_SIZE: Mutex<[f32; 2]> = Mutex::new([0.0; 2]);
/// Last drawn widget rectangle, for hit testing.
static BOX: Mutex<[f32; 4]> = Mutex::new([0.0; 4]);
/// Whether the widget was actually drawn this frame and can take input.
static ARMED: AtomicBool = AtomicBool::new(false);

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn clamp_anchor(pos: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    let max_x = (size[0] - ROW_W - EDGE).max(EDGE);
    let max_y = (size[1] - WIDGET_H - EDGE).max(EDGE);
    [
        pos[0].clamp(EDGE, max_x),
        pos[1].clamp(EDGE, max_y),
    ]
}

/// Default top-left: immediately left of the hotbar, level with its icons.
fn default_anchor(size: [f32; 2]) -> [f32; 2] {
    let hotbar_x = ((size[0] - HOTBAR_W) * 0.5).floor();
    let icon_y = size[1] - HOTBAR_H + 3.0;
    let text_y = icon_y - TEXT_GAP;
    clamp_anchor([hotbar_x - HOTBAR_GAP - ROW_W, text_y], size)
}

fn current_anchor(size: [f32; 2]) -> [f32; 2] {
    // Copy the Option out first: holding the guard across grab_move would
    // recursively lock GRAB and trap on wasm's no-threads mutex.
    let active = *lock(&GRAB);
    if let Some(grab) = active {
        if let Some(pos) = grab_move(grab.id, grab.cur) {
            return pos;
        }
    }
    match *lock(&ANCHOR) {
        Some(normal) => clamp_anchor([normal[0] * size[0], normal[1] * size[1]], size),
        None => default_anchor(size),
    }
}

fn hit(at: [f32; 2], pad: f32) -> bool {
    if !ARMED.load(Ordering::Relaxed) {
        return false;
    }
    let [x, y, w, h] = *lock(&BOX);
    w > 0.0
        && h > 0.0
        && at[0] >= x - pad
        && at[1] >= y - pad
        && at[0] <= x + w + pad
        && at[1] <= y + h + pad
}

fn grab_begin(id: u64, at: [f32; 2], host: &dyn ClientHost) {
    let size = *lock(&GUI_SIZE);
    let origin = current_anchor(size);
    *lock(&GRAB) = Some(Grab {
        id,
        start: at,
        origin,
        t0: host.millis(),
        cur: at,
    });
}

fn grab_move(id: u64, at: [f32; 2]) -> Option<[f32; 2]> {
    let gui = *lock(&GUI_SIZE);
    if gui[0] <= 0.0 {
        return None;
    }
    let mut slot = lock(&GRAB);
    let grab = slot.as_mut()?;
    if grab.id != id {
        return None;
    }
    grab.cur = at;
    let want = [
        grab.origin[0] + at[0] - grab.start[0],
        grab.origin[1] + at[1] - grab.start[1],
    ];
    Some(clamp_anchor(want, gui))
}

/// Finish a grab: returns true when this id owned a grab (even a motionless
/// press), consuming the matching release. A real movement saves the new spot.
fn grab_end(host: &dyn ClientHost, id: u64, at: [f32; 2]) -> bool {
    let grabbed = *lock(&GRAB);
    let Some(grab) = grabbed else {
        return false;
    };
    if grab.id != id {
        return false;
    }
    *lock(&GRAB) = None;
    let dx = at[0] - grab.start[0];
    let dy = at[1] - grab.start[1];
    if (dx * dx + dy * dy).sqrt() < DRAG_SLOP {
        return true;
    }
    let gui = *lock(&GUI_SIZE);
    if gui[0] <= 0.0 || gui[1] <= 0.0 {
        return true;
    }
    let pos = clamp_anchor([grab.origin[0] + dx, grab.origin[1] + dy], gui);
    let normal = [
        (pos[0] / gui[0]).clamp(0.0, 1.0),
        (pos[1] / gui[1]).clamp(0.0, 1.0),
    ];
    *lock(&ANCHOR) = Some(normal);
    save_anchor(host, normal);
    true
}

fn load_anchor(host: &dyn ClientHost) -> Option<[f32; 2]> {
    let path = ConfigPath::new(UI_PATH).ok()?;
    let bytes = host.config_files().read(&path).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("x=") {
            x = v.trim().parse::<f32>().ok();
        } else if let Some(v) = line.strip_prefix("y=") {
            y = v.trim().parse::<f32>().ok();
        }
    }
    let (x, y) = (x?, y?);
    if x.is_finite() && y.is_finite() {
        Some([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)])
    } else {
        None
    }
}

fn save_anchor(host: &dyn ClientHost, pos: [f32; 2]) {
    let Ok(path) = ConfigPath::new(UI_PATH) else {
        return;
    };
    let text = format!("x={:.5}\ny={:.5}\n", pos[0], pos[1]);
    let _ = host.config_files().write(&path, text.as_bytes());
}

/// Client tick: load the saved spot once in a world and poll the mouse while
/// a mouse drag is active (the HUD has no mouse-move hook in gameplay).
pub fn tick(host: &mut dyn ClientHost) {
    if !host.playing() {
        *lock(&GRAB) = None;
        return;
    }
    if !LOADED.swap(true, Ordering::Relaxed) {
        *lock(&ANCHOR) = load_anchor(host as &dyn ClientHost);
    }
    if host.observed_screen_id().is_some() {
        *lock(&GRAB) = None;
        return;
    }
    let active = *lock(&GRAB);
    if let Some(grab) = active {
        if host.millis().saturating_sub(grab.t0) > STALE_MS {
            *lock(&GRAB) = None;
            return;
        }
        if grab.id == MOUSE_ID {
            let cur = host.cursor();
            let _ = grab_move(MOUSE_ID, cur);
        }
    }
}

/// Mouse press/release on the HUD in gameplay: a press inside the row starts
/// a drag and is consumed so it never becomes an attack or block break.
pub fn mouse(host: &mut dyn ClientHost, event: &mut MouseButtonPreEvent) -> Flow {
    if event.button != 0 {
        return Flow::Continue;
    }
    let cursor = host.cursor();
    if event.pressed {
        if !host.playing() || host.observed_screen_id().is_some() {
            return Flow::Continue;
        }
        let free = lock(&GRAB).is_none();
        if free && hit(cursor, 2.0) {
            grab_begin(MOUSE_ID, cursor, host as &dyn ClientHost);
            return Flow::Cancel;
        }
        return Flow::Continue;
    }
    if grab_end(host as &dyn ClientHost, MOUSE_ID, cursor) {
        Flow::Cancel
    } else {
        Flow::Continue
    }
}

/// Touch drag: finger down inside the row grabs it, move follows the finger,
/// release stores the spot. `point` is normalised 0..1 across the HUD.
pub fn touch(host: &mut dyn ClientHost, event: &mut TouchInputEvent) -> Flow {
    let gui = *lock(&GUI_SIZE);
    if gui[0] <= 0.0 || gui[1] <= 0.0 {
        return Flow::Continue;
    }
    let at = [event.point[0] * gui[0], event.point[1] * gui[1]];
    match event.phase {
        0 => {
            let free = lock(&GRAB).is_none();
            if free
                && host.playing()
                && host.observed_screen_id().is_none()
                && hit(at, 4.0)
            {
                grab_begin(event.id, at, host as &dyn ClientHost);
                return Flow::Cancel;
            }
        }
        1 => {
            if grab_move(event.id, at).is_some() {
                return Flow::Cancel;
            }
        }
        2 | 3 => {
            if grab_end(host as &dyn ClientHost, event.id, at) {
                return Flow::Cancel;
            }
        }
        _ => {}
    }
    Flow::Continue
}

/// One frame's armour row: only worn pieces draw, each in its own fixed cell.
/// While dragged, the whole row follows the pointer and gets an amber frame.
pub fn draw(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    if host.camera().is_none() || crate::hud::screen_quiet(host) {
        ARMED.store(false, Ordering::Relaxed);
        *lock(&BOX) = [0.0; 4];
        return;
    }
    let Some(player) = host.local_player() else {
        ARMED.store(false, Ordering::Relaxed);
        *lock(&BOX) = [0.0; 4];
        return;
    };
    let Some(living) = host.living(player.entity()) else {
        ARMED.store(false, Ordering::Relaxed);
        *lock(&BOX) = [0.0; 4];
        return;
    };
    let size = event.batch.size();
    *lock(&GUI_SIZE) = size;
    let anchor = current_anchor(size);
    let text_y = anchor[1];
    let icon_y = text_y + TEXT_GAP;
    let dragging = lock(&GRAB).is_some();
    let mut drawn = false;
    for (index, slot) in ARMOUR.iter().enumerate() {
        let Some(stack) = living.equipment(host, *slot) else {
            continue;
        };
        let Some(max) = host.max_damage(stack.item()) else {
            continue;
        };
        if max == 0 {
            continue;
        }
        let left = max.saturating_sub(stack.damage().min(max));
        // 四舍五入到整数百分比。
        let percent = (left.saturating_mul(100).saturating_add(max / 2)) / max;
        let colour = if left.saturating_mul(100) > max.saturating_mul(50) {
            PLENTY
        } else if left.saturating_mul(100) > max.saturating_mul(20) {
            WEARING
        } else {
            SPENT
        };
        let cell_x = anchor[0] + index as f32 * CELL;
        let icon_x = cell_x + (CELL - ICON) * 0.5;
        // The real stack, so an enchanted piece keeps its glint in the row.
        event.batch.item_stack(&stack, [icon_x, icon_y], ICON);
        // Vanilla-style durability bar: dark backing with the filled part in
        // the same colour as the percentage.
        let bar_x = icon_x + BAR_INSET;
        let bar_w = ICON - BAR_INSET * 2.0;
        let bar_y = icon_y + BAR_Y;
        event.batch.fill([bar_x, bar_y, bar_w, BAR_H], 0xFF10_1010);
        let filled = bar_w * (left as f32 / max as f32).clamp(0.0, 1.0);
        if filled > 0.0 {
            event.batch.fill([bar_x, bar_y, filled, BAR_H], colour);
        }
        // 设置：0 = 百分比，1 = 剩余耐久数字。
        let use_number = host.setting_choice("durabilitystyle").unwrap_or(0) != 0;
        let label = if use_number { left.to_string() } else { format!("{percent}%") };
        // 用 3×5 像素小字体绘制，比原版 8px 字小一半，避免相邻护甲文字遮挡。
        draw_tiny_text(event.batch, &label, cell_x, text_y + 2.0, colour, CELL);
        drawn = true;
    }
    if drawn {
        *lock(&BOX) = [anchor[0], anchor[1], ROW_W, WIDGET_H];
        ARMED.store(true, Ordering::Relaxed);
        if dragging {
            draw_drag_edge(event, anchor);
        }
    } else {
        ARMED.store(false, Ordering::Relaxed);
        *lock(&BOX) = [0.0; 4];
    }
}

/// 3×5 像素迷你数字字体：只用 fill 画，稳定无缺字，宽 4px/字符。
fn draw_tiny_text(batch: &mut dyn mod_api::DrawContext, text: &str, cell_x: f32, y: f32, colour: u32, cell: f32) {
    let glyphs: &[[u8; 5]] = &[
        [0b111,0b101,0b101,0b101,0b111], // 0
        [0b010,0b110,0b010,0b010,0b111], // 1
        [0b111,0b001,0b111,0b100,0b111], // 2
        [0b111,0b001,0b111,0b001,0b111], // 3
        [0b101,0b101,0b111,0b001,0b001], // 4
        [0b111,0b100,0b111,0b001,0b111], // 5
        [0b111,0b100,0b111,0b101,0b111], // 6
        [0b111,0b001,0b010,0b010,0b010], // 7
        [0b111,0b101,0b111,0b101,0b111], // 8
        [0b111,0b101,0b111,0b001,0b111], // 9
    ];
    let percent = [0b101u8,0b001,0b010,0b100,0b101];
    let chars: Vec<&[u8;5]> = text.chars().filter_map(|c| match c {
        '0'..='9' => glyphs.get((c as u8 - b'0') as usize),
        '%' => Some(&percent),
        _ => None,
    }).collect();
    let total_w = chars.len() as f32 * 4.0 - 1.0;
    let x0 = cell_x + ((cell - total_w) * 0.5).max(0.0);
    for (i, g) in chars.iter().enumerate() {
        let gx = x0 + i as f32 * 4.0;
        for (row, bits) in g.iter().enumerate() {
            for col in 0..3u8 {
                if bits & (1 << (2 - col)) != 0 {
                    // 阴影 + 主色
                    batch.fill([gx + col as f32 + 1.0, y + row as f32 + 1.0, 1.0, 1.0], 0xAA00_0000);
                    batch.fill([gx + col as f32, y + row as f32, 1.0, 1.0], colour);
                }
            }
        }
    }
}

fn draw_drag_edge(event: &mut GuiRenderPostEvent<'_>, anchor: [f32; 2]) {
    let x = anchor[0] - 2.0;
    let y = anchor[1] - 1.0;
    let w = ROW_W + 4.0;
    let h = WIDGET_H + 2.0;
    event.batch.fill([x, y, w, 1.0], DRAG_EDGE);
    event.batch.fill([x, y + h - 1.0, w, 1.0], DRAG_EDGE);
    event.batch.fill([x, y, 1.0, h], DRAG_EDGE);
    event.batch.fill([x + w - 1.0, y, 1.0, h], DRAG_EDGE);
}