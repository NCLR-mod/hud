//! 0.5.21：快捷栏切换到附魔物品时，用原版的物品浮窗（tooltip）样式列出它的附魔。
//!
//! 只在本地玩家的选中槽真正变化时触发，内容取自主手物品的 `minecraft:enchantments`
//! 或 `minecraft:stored_enchantments` 组件；附魔名走原版翻译键
//! `enchantment.<命名空间>.<路径>`，等级走 `enchantment.level.<级>`，颜色和原版一样
//! 为灰色、诅咒为红色，单级附魔（如经验修补）不带等级后缀。浮窗由 `gui_tooltip`
//! 按原版样式绘制，放在快捷栏上方原版物品名的上面，停留 2 秒。

use std::sync::Mutex;

use mod_api::text::TextStyle;
use mod_api::{
    ClientHost, Compound, EquipmentSlot, GuiRenderPostEvent, ItemStack, Tag, Text,
};

/// 和原版切换物品时物品名停留的 40 tick 对齐。
const SHOW_MS: u64 = 2000;

struct Notice {
    lines: Vec<Text>,
    shown_at: u64,
}

static LAST_SLOT: Mutex<Option<usize>> = Mutex::new(None);
static NOTICE: Mutex<Option<Notice>> = Mutex::new(None);

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn field<'a>(data: &'a Compound, name: &str) -> Option<&'a Tag> {
    data.iter()
        .find(|(key, _)| key.to_string_lossy() == name)
        .map(|(_, tag)| tag)
}

fn number(tag: &Tag) -> i64 {
    match tag {
        Tag::Byte(value) => *value as i64,
        Tag::Short(value) => *value as i64,
        Tag::Int(value) => *value as i64,
        Tag::Long(value) => *value,
        _ => 0,
    }
}

/// `minecraft:tooltip_display` 是否让这个组件对应的提示行隐藏。
fn tooltip_hidden(patch: &Compound, component: &str) -> bool {
    let Some(Tag::Compound(display)) = field(patch, "minecraft:tooltip_display") else {
        return false;
    };
    if let Some(hide) = field(display, "hide_tooltip") {
        if number(hide) != 0 {
            return true;
        }
    }
    let Some(Tag::List(list)) = field(display, "hidden_components") else {
        return false;
    };
    list.iter().any(|tag| match tag {
        Tag::String(name) => name.to_string_lossy() == component,
        _ => false,
    })
}

/// 一个附魔组件里的 `(附魔 id, 等级)`，按组件里的顺序。这个游戏的组件是直接的
/// id→等级表，老存档会包一层 `levels`，两种都读；`show_in_tooltip` 不是附魔。
fn entries_of(patch: &Compound, component: &str) -> Vec<(String, u32)> {
    let Some(Tag::Compound(compound)) = field(patch, component) else {
        return Vec::new();
    };
    let map = match field(compound, "levels") {
        Some(Tag::Compound(levels)) => levels,
        _ => compound,
    };
    let mut out = Vec::new();
    for (key, value) in map.iter() {
        let id = key.to_string_lossy();
        if id == "levels" || id == "show_in_tooltip" {
            continue;
        }
        let level = number(value);
        if level > 0 {
            out.push((id.to_string(), level as u32));
        }
    }
    out
}

/// 原版物品浮窗里这个物品的附魔行。没有附魔（或提示被隐藏）时为空。
fn enchant_lines(host: &dyn ClientHost, stack: &ItemStack) -> Vec<Text> {
    let Some(patch) = stack.components().map(|components| components.as_nbt()) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for component in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
        if !tooltip_hidden(patch, component) {
            entries.extend(entries_of(patch, component));
        }
    }
    if entries.is_empty() {
        return Vec::new();
    }
    let registry = host.enchantments();
    entries
        .into_iter()
        .map(|(id, level)| {
            let info = registry.iter().find(|info| info.id == id);
            let curse = info
                .map(|info| info.curse)
                .unwrap_or_else(|| id.ends_with("_curse"));
            let max_level = info.map(|info| info.max_level).unwrap_or(0);
            let key = format!("enchantment.{}", id.replace(':', "."));
            let mut style = TextStyle::default();
            style.color = Some(if curse { "red" } else { "gray" }.to_owned());
            let mut line = Text::translate(key, Vec::new()).with_style(style);
            // Enchantment.getFullname: 只有一级的附魔（经验修补、精准采集……）不写等级。
            if level != 1 || max_level != 1 {
                line = line.append(Text::literal(" "));
                if level <= 10 {
                    line = line.append(Text::translate(
                        format!("enchantment.level.{level}"),
                        Vec::new(),
                    ));
                } else {
                    line = line.append(Text::literal(level.to_string()));
                }
            }
            line
        })
        .collect()
}

/// 每个客户端 tick：看快捷栏选中槽有没有变；变了就检查新主手的附魔。
pub fn tick(host: &mut dyn ClientHost) {
    if !host.playing() {
        *lock(&LAST_SLOT) = None;
        *lock(&NOTICE) = None;
        return;
    }
    let Some(player) = host.local_player() else {
        return;
    };
    let Some(slot) = player.selected_slot(host) else {
        return;
    };
    let previous = *lock(&LAST_SLOT);
    *lock(&LAST_SLOT) = Some(slot);
    // 进入世界后的第一帧只记下当前槽，不算一次切换。
    if previous.is_none() || previous == Some(slot) {
        return;
    }
    if !host.setting_bool("enchantnotice").unwrap_or(true) {
        *lock(&NOTICE) = None;
        return;
    }
    let stack = host
        .living(player.entity())
        .and_then(|living| living.equipment(host, EquipmentSlot::MainHand));
    let lines = stack
        .as_ref()
        .map(|stack| enchant_lines(host, stack))
        .unwrap_or_default();
    if lines.is_empty() {
        *lock(&NOTICE) = None;
    } else {
        *lock(&NOTICE) = Some(Notice {
            lines,
            shown_at: host.millis(),
        });
    }
}

/// 每帧 GUI 之后：还有提示没过期就按原版浮窗画出来。
pub fn draw(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    if crate::hud::screen_quiet(host) {
        return;
    }
    let now = host.millis();
    let lines = {
        let notice = lock(&NOTICE);
        match notice.as_ref() {
            Some(notice) if now.saturating_sub(notice.shown_at) < SHOW_MS => notice.lines.clone(),
            _ => return,
        }
    };
    let mut width = 0.0f32;
    for line in &lines {
        if let Ok(line_width) = host.text_width(line) {
            width = width.max(line_width as f32);
        }
    }
    let height = if lines.len() == 1 {
        8.0
    } else {
        10.0 * lines.len() as f32
    };
    let gui = event.batch.size();
    // 原版浮窗的框在文字外扩 12 px。框底压在快捷栏上方原版物品名（高 59）再往上 5 px。
    let x = ((gui[0] - width) * 0.5).max(16.0);
    let y = (gui[1] - 64.0 - 12.0 - height).max(16.0);
    // gui_tooltip 的 at 是光标位置：内容画在 (at.x + 12, at.y - 12)。
    let _ = event.batch.gui_tooltip(&lines, [x - 12.0, y + 12.0]);
}
