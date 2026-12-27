//! The target inspector: a small panel over the crosshair's target.
//!
//! Point at anything and a box at the top of the screen names it. A block
//! shows its name, the mod it comes from and the pickaxe that mines it best;
//! a mob shows its name, source, its potion effects (0.5.6: label, level and
//! time left, buffs green and debuffs red), its health as a row of hearts
//! (the player HUD's own shape) and its armor; a container - a chest, a
//! furnace - shows what stands inside as one thumbnail per kind of item,
//! counted, so a closed chest can be read at a glance.
//!
//! Most of the panel is built on the client each frame, from data both sides
//! share: names in the player's own language and registry tags
//! (`mineable/pickaxe`, `needs_iron_tool`). A few facts only the
//! server holds - a mob's health and armor, and a closed container's items
//! (the client's copy of a chest carries none) - travel by one payload: the
//! client asks when the target changes (and twice a second after, so a
//! fight's numbers stay live), the server answers with short tagged lines the
//! client renders its own way. While a screen of any kind is open the panel
//! steps aside: it is a look-up tool for the world, not for menus.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use mod_api::{
    ClientMiningPrediction,
    ClientHost, ComponentId, Compound, CrosshairTarget, DrawContext, GuiRenderPostEvent, Host,
    IPayloadContext, Identifier, ItemKey, ItemResource, ItemStack, ItemTooltipEvent, LevelRef,
    PlayerRef, ScreenRenderPostEvent, ServerHost, Tag, Text, ToClient, ToServer,
};

/// The client->server channel carrying one target question.
pub const ASK_CHANNEL: &str = "hud:hud_ask";

/// The server->client channel carrying the answer for a question.
pub const INFO_CHANNEL: &str = "hud:hud_info";

/// How often the same target is asked again anyway, in milliseconds: health
/// counts down during a fight and a furnace keeps burning while watched.
const REASK_MS: u64 = 500;

/// 0.3.2：手上物品总数的刷新间隔。250 ms ≈ 4 次/秒，搭路时那个 x{N} 跟着
/// 手上的方块一起掉，看着就是"实时"。原来只在准星目标变化时才问，站着连搭
/// 就会一直停在旧数字。
const HAND_MS: u64 = 250;

/// How long a screen's presence keeps the panel hidden, in milliseconds: the
/// screen hooks and this draw take turns inside one frame's GUI pass.
const SCREEN_QUIET_MS: u64 = 250;

/// A drawn line: its text and its colour.
type Line = (String, u32);

/// The question token, given once at registration.
static ASK_TOKEN: Mutex<Option<ToServer<String>>> = Mutex::new(None);

/// The answer token, given once at registration.
static INFO_TOKEN: Mutex<Option<ToClient<String>>> = Mutex::new(None);

/// The questions received and not yet answered, one per asking player.
static QUEUE: LazyLock<Mutex<Vec<(PlayerRef, String)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// The last answer text received, tagged with the target it describes.
static CACHE: Mutex<Option<String>> = Mutex::new(None);

/// The main-hand item's id and how many of that item the whole inventory
/// holds. Only the server can count a backpack, so it rides beside the target
/// answers.
static HAND_TOTAL: Mutex<Option<(String, u32)>> = Mutex::new(None);

/// The target key of the question currently in flight.
static LAST_KEY: Mutex<Option<String>> = Mutex::new(None);

/// 0.5.16：鼠标悬停在末影箱/潜影盒上时，服务端答回来的末影箱物品（合并同类）。
static ENDER_CACHE: Mutex<Option<Vec<(String, i64, bool)>>> = Mutex::new(None);

/// `millis` of the last ender-chest question sent.
static LAST_ENDER_ASK: AtomicU64 = AtomicU64::new(0);

/// `millis` of the last frame the mouse was over an ender chest item.
static HOVER_ENDER: AtomicU64 = AtomicU64::new(0);

/// `millis` of the last question sent.
static LAST_ASK: AtomicU64 = AtomicU64::new(0);

/// `millis` of the last hand-total refresh sent.
static LAST_HAND: AtomicU64 = AtomicU64::new(0);

/// `millis` of the last frame a screen was drawn: the panel hides itself for
/// as long as any screen is up.
static SCREEN_SEEN: AtomicU64 = AtomicU64::new(0);

/// The heart row's flash: the target's key, its health at the last look, and
/// `millis` until which the row blinks. Any change of health sets it - a hit
/// or a heal - so a regenerating mob animates as well as a wounded one.
static HP_WATCH: LazyLock<Mutex<Option<(String, f32, u64)>>> = LazyLock::new(|| Mutex::new(None));
/// 最近一次客户端挖掘预测：目标坐标、进度 0..1、时间戳（毫秒）。
static MINING: LazyLock<Mutex<Option<([i32; 3], f32, u64)>>> = LazyLock::new(|| Mutex::new(None));

pub fn record_mining(host: &dyn ClientHost, prediction: &ClientMiningPrediction) {
    let p = prediction.pos;
    if let Ok(mut m) = MINING.lock() {
        *m = Some(([p[0], p[1], p[2]], prediction.progress.clamp(0.0, 1.0), host.millis()));
    }
}

/// Lock a static table, reading through a poisoned lock rather than panicking
/// on every later call: one hook panic must not break the mod for the session.
fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keep the two payload tokens at registration; the frozen load table holds
/// the declarations from then on.
pub fn install(ask: ToServer<String>, info: ToClient<String>) {
    *lock(&ASK_TOKEN) = Some(ask);
    *lock(&INFO_TOKEN) = Some(info);
}

/// Each screen frame: stamp the moment so the world panel steps aside, and
/// draw the contents panel when the pointer rests on an ender chest or a
/// shulker box item in a slot.
pub fn screen_draw(host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
    let now = host.millis();
    SCREEN_SEEN.store(now, Ordering::Relaxed);
    let mouse = event.screen.mouse;
    let mut hover_ender = false;
    let mut show: Option<(String, Vec<ItemStack>, Option<String>)> = None;
    if event.screen.slots > 0 {
        if let Some(player) = host.local_player() {
            if let Some(menu) = player.container_menu(host) {
                if let Some(boxes) = menu.slot_boxes(host) {
                    let mut hit: Option<usize> = None;
                    for (index, slot) in boxes.iter().enumerate() {
                        if let Some(rect) = slot {
                            let [x, y, w, h] = *rect;
                            if mouse[0] >= x && mouse[0] < x + w && mouse[1] >= y && mouse[1] < y + h {
                                hit = Some(index);
                                break;
                            }
                        }
                    }
                    if let Some(index) = hit {
                        if let Some(Some(stack)) = menu.slot(host, index) {
                            let id = stack.item().id(host);
                            if id == "minecraft:ender_chest" {
                                hover_ender = true;
                                let cache = lock(&ENDER_CACHE).clone();
                                match cache {
                                    Some(list) => {
                                        let items: Vec<ItemStack> = list
                                            .iter()
                                            .filter_map(|(item_id, count, foil)| {
                                                let key = Identifier::parse(item_id)
                                                    .ok()
                                                    .and_then(|ident| host.item_key(&ident))?;
                                                Some(preview_stack(host, key, *foil, *count))
                                            })
                                            .collect();
                                        let note = if items.is_empty() {
                                            Some("空".to_owned())
                                        } else {
                                            None
                                        };
                                        show = Some(("末影箱内容".to_owned(), items, note));
                                    }
                                    None => {
                                        let asked = LAST_ENDER_ASK.load(Ordering::Relaxed);
                                        let note = if asked > 0 && now.saturating_sub(asked) > 1500 {
                                            "无法读取（服务器未装同版本模组）".to_owned()
                                        } else {
                                            "读取中…".to_owned()
                                        };
                                        show = Some(("末影箱内容".to_owned(), Vec::new(), Some(note)));
                                    }
                                }
                            } else if id.ends_with("_shulker_box") {
                                let items = shulker_items(host, &stack);
                                let note = if items.is_empty() {
                                    Some("空".to_owned())
                                } else {
                                    None
                                };
                                show = Some(("潜影盒内容".to_owned(), items, note));
                            }
                        }
                    }
                }
            }
        }
    }
    if hover_ender {
        HOVER_ENDER.store(now, Ordering::Relaxed);
    } else {
        HOVER_ENDER.store(0, Ordering::Relaxed);
    }
    if let Some((title, items, note)) = show {
        draw_hover_panel(event.draw, &title, &items, note.as_deref(), mouse);
    }
}

/// 0.5.22：鼠标停在潜影盒物品上时，客户端原本会在原版浮窗里用文字列出箱内的
/// 前几件物品（`1 × 白桦原木`、`还有 N 项未显示……`）。本模组已经有图标网格预览，
/// 这里把那些文字行从物品浮窗里删掉，只留下盒子自己的名字等非内容行；
/// 内容仍由鼠标旁的图标小窗显示。
pub fn strip_container_tooltip(host: &dyn ClientHost, event: &mut ItemTooltipEvent<'_>) {
    let id = event.stack.item().id(host);
    if !id.ends_with("_shulker_box") || event.lines.len() <= 1 {
        return;
    }
    let mut kept: Vec<(Text, u32)> = Vec::with_capacity(event.lines.len());
    for (index, (line, color)) in event.lines.drain(..).enumerate() {
        // 第 0 行永远是物品名字，不碰；只筛后面的容器摘要行。
        if index > 0 && is_container_summary(host, &line) {
            continue;
        }
        kept.push((line, color));
    }
    *event.lines = kept;
}

/// 判断一行是不是物品浮窗里的“箱内物品”摘要：数量 × 名字，或“还有 N 项未显示……”。
fn is_container_summary(host: &dyn ClientHost, line: &Text) -> bool {
    let Ok(plain) = host.text_string(line) else {
        return false;
    };
    let text = plain.trim();
    if text.is_empty() {
        return false;
    }
    if text.contains("项未显示") || text.contains("未显示…") {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.ends_with("more...") || lower.ends_with("more…") {
        return true;
    }
    // `1 × 白桦原木` / `52 × 圆石` / `1 x Stone`：开头是数量，后面紧跟乘号。
    let digits_end = text
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit())
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    if digits_end == 0 {
        return false;
    }
    let rest = text[digits_end..].trim_start();
    rest.starts_with('×') || rest.starts_with('x') || rest.starts_with('X')
}

/// 0.5.20：潜影盒物品自带的 `minecraft:container` 组件里有什么。每个条目
/// 本身就是一份带 `id`、`count`、`components` 的物品 NBT，用 `from_nbt`
/// 还原成完整物品栈，附魔光效、耐久条等都会跟着保留；相同外观的堆叠合并。
fn shulker_items(host: &dyn ClientHost, stack: &ItemStack) -> Vec<ItemStack> {
    let mut items: Vec<ItemStack> = Vec::new();
    let Some(components) = stack.components() else {
        return items;
    };
    let nbt = components.as_nbt();
    let container = nbt
        .iter()
        .find(|(key, _)| key.to_string_lossy() == "minecraft:container")
        .map(|(_, tag)| tag);
    let Some(Tag::List(list)) = container else {
        return items;
    };
    for entry in list.iter() {
        let Tag::Compound(entry) = entry else {
            continue;
        };
        let Some(Tag::Compound(item)) = field(entry, "item") else {
            continue;
        };
        let Some(item_stack) = ItemStack::from_nbt(host, item) else {
            continue;
        };
        let count = item_stack.count();
        if let Some(existing) = items
            .iter_mut()
            .find(|seen| seen.is_stackable_with(&item_stack))
        {
            let total = existing.count().saturating_add(count);
            let _ = existing.set_count(total);
        } else if items.len() < 27 {
            items.push(item_stack);
        }
    }
    items
}

/// 0.5.20：客户端还原预览用的物品栈。`foil` 来自服务端回答的 `I` 行第三列，
/// 为真时给它挂上原版的附魔光效覆盖组件，`item_stack` 就会像背包里一样带紫光。
fn preview_stack(host: &dyn Host, key: ItemKey, foil: bool, count: i64) -> ItemStack {
    let count = count.clamp(1, u32::MAX as i64) as u32;
    let mut stack = ItemStack::of(key);
    let _ = stack.set_count(count);
    if foil {
        if let Some(id) = ComponentId::new("minecraft:enchantment_glint_override") {
            let resource = ItemResource::of(&stack);
            if let Ok(resource) = resource.with_component(host, &id, Tag::Byte(1)) {
                if let Some(foiled) = resource.to_stack(count) {
                    stack = foiled;
                }
            }
        }
    }
    stack
}

/// 0.5.20：解析 `I <id> <count> [foil]` 行；第三列缺省（旧服务端）按无光效。
fn parse_item_line(rest: &str) -> Option<(String, i64, bool)> {
    let mut parts = rest.split_whitespace();
    let id = parts.next()?.to_owned();
    let count = parts.next()?.parse::<i64>().ok()?;
    let foil = parts.next().is_some_and(|token| token == "1");
    Some((id, count, foil))
}

/// 物品栈带不带附魔光效：读组件里的附魔表或原版 glint override。
fn stack_has_foil(stack: &ItemStack) -> bool {
    match stack.components() {
        Some(components) => patch_has_foil(components.as_nbt()),
        None => false,
    }
}

fn patch_has_foil(patch: &Compound) -> bool {
    if let Some(value) = field(patch, "minecraft:enchantment_glint_override") {
        let on = match value {
            Tag::Byte(v) => *v != 0,
            Tag::Int(v) => *v != 0,
            _ => false,
        };
        if on {
            return true;
        }
    }
    for key in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
        if let Some(tag) = field(patch, key) {
            if let Tag::Compound(compound) = tag {
                let nonempty = match field(compound, "levels") {
                    Some(Tag::Compound(levels)) => !levels.is_empty(),
                    Some(_) => true,
                    None => !compound.is_empty(),
                };
                if nonempty {
                    return true;
                }
            }
        }
    }
    false
}

/// 方块实体旧式 NBT 条目（`components` 或更老的 `tag`）里看不看得到附魔。
fn nbt_item_foil(item: &Compound) -> bool {
    if let Some(Tag::Compound(components)) = field(item, "components") {
        if patch_has_foil(components) {
            return true;
        }
    }
    if let Some(Tag::Compound(tag)) = field(item, "tag") {
        if let Some(Tag::List(list)) = field(tag, "Enchantments") {
            if !list.is_empty() {
                return true;
            }
        }
        if let Some(value) = field(tag, "EnchantmentGlintOverride") {
            if number(Some(value)) != 0 {
                return true;
            }
        }
    }
    false
}

/// 0.5.16：鼠标旁的物品浮窗——标题、可选提示行（空/读取中）和最多 27 格的物品缩略图。
fn draw_hover_panel(
    draw: &mut dyn DrawContext,
    title: &str,
    items: &[ItemStack],
    note: Option<&str>,
    mouse: [f32; 2],
) {
    const CELL: f32 = 22.0;
    const LINE_H: f32 = 10.0;
    const MARGIN: f32 = 10.0;
    let gui = draw.size();
    let cols = items.len().min(9);
    let rows = items.len().div_ceil(9);
    let grid_w = cols as f32 * CELL;
    let grid_h = rows as f32 * CELL;
    let mut body = draw.text_width(title).max(grid_w);
    if let Some(text) = note {
        body = body.max(draw.text_width(text));
    }
    let lines = 1usize + usize::from(note.is_some());
    let height = lines as f32 * LINE_H + if rows > 0 { grid_h + 2.0 } else { 0.0 };
    let w = body + MARGIN * 2.0;
    let h = height + MARGIN * 2.0;
    let mut x = mouse[0] + 14.0;
    let mut y = mouse[1] + 10.0;
    if x + w > gui[0] - 4.0 {
        x = mouse[0] - w - 12.0;
    }
    if y + h > gui[1] - 4.0 {
        y = mouse[1] - h - 10.0;
    }
    x = x.clamp(4.0, (gui[0] - w - 4.0).max(4.0));
    y = y.clamp(4.0, (gui[1] - h - 4.0).max(4.0));
    let frame = [x, y, w, h];
    draw.gui_nine_slice("gui/sprites/tooltip/background", frame, 0xFFFF_FFFF);
    draw.gui_nine_slice("gui/sprites/tooltip/frame", frame, 0xFFFF_FFFF);
    let tx = x + MARGIN;
    let ty = y + MARGIN;
    draw.text(title, [tx, ty], 0xFFFF_FFFF, true);
    if let Some(text) = note {
        draw.text(text, [tx, ty + LINE_H], 0xFFAA_AAAA, true);
    }
    if rows > 0 {
        let gy = ty + lines as f32 * LINE_H + 2.0;
        for (index, stack) in items.iter().enumerate() {
            let gx = tx + (index % 9) as f32 * CELL;
            let cy = gy + (index / 9) as f32 * CELL;
            draw.item_stack(stack, [gx, cy], 18.0);
            let count = stack.count();
            if count > 1 {
                let label = count.to_string();
                let lx = (gx + 18.0 - draw.text_width(&label)).max(gx - 2.0);
                draw.text(&label, [lx, cy + 10.0], 0xFFFF_FFFF, true);
            }
        }
    }
}

/// Whether a screen was drawn a moment ago: the world panels - this one and
/// the durability column - step aside for it.
pub fn screen_quiet(host: &dyn ClientHost) -> bool {
    host.millis()
        .saturating_sub(SCREEN_SEEN.load(Ordering::Relaxed))
        < SCREEN_QUIET_MS
}

/// A target's one-line identity, the question and answer share: `b x y z`
/// for a block, `e id` for an entity. Empty for anything else.
fn target_key(target: &CrosshairTarget) -> String {
    match target {
        CrosshairTarget::Block { pos, .. } => format!("b {} {} {}", pos.x, pos.y, pos.z),
        CrosshairTarget::Entity { entity, .. } => format!("e {}", entity.id()),
        _ => String::new(),
    }
}

/// Each client tick: ask after the server-only facts when the target under
/// the crosshair changes, and twice a second while it stays.
pub fn pump(host: &mut dyn ClientHost) {
    // 0.6.11：只在本机玩家已经进入世界后发请求。client_tick_post 在菜单、
    // 加载和切世界时也会跑，这时没有可对应的服务端玩家；发过去只会被拒。
    if host.local_player().is_none() {
        *lock(&LAST_KEY) = None;
        return;
    }
    let token = lock(&ASK_TOKEN).clone();
    let Some(token) = token else { return };
    let now = host.millis();
    // 0.3.2：手上物品总数跟准星无关，按固定节奏问一次。原来只在"准星命中
    // 的东西变了"时才问，于是站着一直搭路／挖矿时那个 x{N} 永远是旧数字。
    if now.saturating_sub(LAST_HAND.load(Ordering::Relaxed)) >= HAND_MS
        && token.send(host, &"w".to_string()).is_ok()
    {
        LAST_HAND.store(now, Ordering::Relaxed);
    }
    // 0.5.16：鼠标停在末影箱物品上时，按节奏向服务端要玩家末影箱里的物品。
    if now.saturating_sub(HOVER_ENDER.load(Ordering::Relaxed)) < 300
        && now.saturating_sub(LAST_ENDER_ASK.load(Ordering::Relaxed)) >= REASK_MS
        && token.send(host, &"x".to_string()).is_ok()
    {
        LAST_ENDER_ASK.store(now, Ordering::Relaxed);
    }
    let Some(target) = host.crosshair_target() else {
        *lock(&LAST_KEY) = None;
        return;
    };
    let key = target_key(&target);
    if key.is_empty() {
        *lock(&LAST_KEY) = None;
        return;
    }
    let changed = lock(&LAST_KEY).as_deref() != Some(key.as_str());
    if !changed && now.saturating_sub(LAST_ASK.load(Ordering::Relaxed)) < REASK_MS {
        return;
    }
    if token.send(host, &key).is_ok() {
        *lock(&LAST_KEY) = Some(key);
        LAST_ASK.store(now, Ordering::Relaxed);
    }
}

/// The client's receiving side: keep the newest answer. Which target it
/// describes is its first line; the drawer checks before showing it.
pub fn handle_info(text: String, _context: &mut dyn IPayloadContext) -> Result<(), String> {
    // 0.5.16：末影箱内容的答复，单独一份缓存，不覆盖准星目标的缓存。
    if text == "x" || text.starts_with("x\n") {
        let mut merged: Vec<(String, i64, bool)> = Vec::new();
        for line in text.lines().skip(1) {
            if let Some(rest) = line.strip_prefix("I ") {
                if let Some((id, count, foil)) = parse_item_line(rest) {
                    if count <= 0 {
                        continue;
                    }
                    if let Some(sum) = merged
                        .iter_mut()
                        .find(|(seen, _, seen_foil)| *seen == id && *seen_foil == foil)
                    {
                        sum.1 += count;
                    } else if merged.len() < 27 {
                        merged.push((id, count, foil));
                    }
                }
            }
        }
        *lock(&ENDER_CACHE) = Some(merged);
        return Ok(());
    }
    // A `W <id> <total>` line rides along with any answer: the main hand's
    // item and how many of it the whole inventory holds.
    if let Some(rest) = text.strip_prefix("W ") {
        let mut parts = rest.split_whitespace();
        if let (Some(id), Some(total)) = (parts.next(), parts.next()) {
            if let Ok(total) = total.parse::<u32>() {
                *lock(&HAND_TOTAL) = Some((id.to_owned(), total));
            }
        }
        // 0.3.2：只带这一行的答复是"手上总数"的单独刷新（`w` 请问），
        // 它不对应任何目标，写进 CACHE 会让面板以为目标是空的、把详情清掉。
        return Ok(());
    }
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("W ") {
            let mut parts = rest.split_whitespace();
            if let (Some(id), Some(total)) = (parts.next(), parts.next()) {
                if let Ok(total) = total.parse::<u32>() {
                    *lock(&HAND_TOTAL) = Some((id.to_owned(), total));
                }
            }
        }
    }
    *lock(&CACHE) = Some(text);
    Ok(())
}

/// How many of `item` the local player's inventory holds, as the server last
/// counted it; `None` when the item in hand is not the one counted.
pub fn hand_count(host: &dyn ClientHost, item: ItemKey) -> Option<u32> {
    let id = item.id(host);
    let totals = lock(&HAND_TOTAL);
    match totals.as_ref() {
        Some((known, total)) if *known == id => Some(*total),
        _ => None,
    }
}

/// The server's receiving side: queue the question. The answer is built on
/// the server tick, where world hosts are safe to read.
pub fn handle_ask(ask: String, context: &mut dyn IPayloadContext) -> Result<(), String> {
    // 0.6.11：加载、切世界或断开边缘可能短暂拿不到发送者；只丢弃这一问。
    // handler 返回 Err 会被引擎当成致命错误，直接断开玩家并弹
    // `a mod's payload handler failed (hud)`。
    let Ok(player) = context.player() else {
        return Ok(());
    };
    let mut queue = lock(&QUEUE);
    // 同一玩家只保留最新一问，服务端卡顿时队列也不会越积越多。
    if let Some(existing) = queue
        .iter_mut()
        .find(|(queued, _)| queued.uuid() == player.uuid())
    {
        *existing = (player, ask);
    } else {
        queue.push((player, ask));
    }
    Ok(())
}

/// The end of a server tick: answer every queued question. The queue is taken
/// out of the lock, not worked on inside it - the sends below run the game's
/// network path, which must never meet a lock this hook still held.
pub fn run(host: &mut dyn ServerHost) {
    let queued = std::mem::take(&mut *lock(&QUEUE));
    if queued.is_empty() {
        return;
    }
    let mut answers: Vec<(PlayerRef, String)> = Vec::new();
    for (player, ask) in queued {
        let reply = answer(host, player, &ask);
        if !reply.is_empty() {
            answers.push((player, reply));
        }
    }
    let token = lock(&INFO_TOKEN).clone();
    let Some(token) = token else { return };
    for (player, reply) in answers {
        let _ = token.send(host, player, &reply);
    }
}

/// The item in the main hand and how many of it the whole inventory holds:
/// the server's own count, because the client's copy of a backpack is not the
/// truth. `None` for an empty hand or a stale body.
fn hand_totals(host: &mut dyn ServerHost, player: PlayerRef) -> Option<(String, u32)> {
    let slot = player.selected_slot(host)? as u32;
    let slots = player.inventory_slots(host)?;
    let held = slots
        .iter()
        .find(|(number, _)| *number == slot)
        .map(|(_, stack)| stack.clone())?;
    let id = held.item().id(host);
    let mut total = 0u32;
    for (_, stack) in &slots {
        if stack.same_item(&held) {
            total = total.saturating_add(stack.count());
        }
    }
    Some((id, total))
}

fn tag_int(tag: Option<&Tag>) -> Option<i64> {
    match tag? {
        Tag::Byte(v) => Some(*v as i64),
        Tag::Short(v) => Some(*v as i64),
        Tag::Int(v) => Some(*v as i64),
        Tag::Long(v) => Some(*v),
        _ => None,
    }
}
fn tag_double(tag: &Tag) -> Option<f64> {
    match tag {
        Tag::Double(bits) => Some(f64::from_bits(*bits)),
        Tag::Float(bits) => Some(f32::from_bits(*bits) as f64),
        Tag::Int(v) => Some(*v as f64),
        _ => None,
    }
}
fn tag_str(data: &Compound, key: &str) -> Option<String> {
    match field(data, key)? {
        Tag::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}
fn tag_compound<'a>(data: &'a Compound, key: &str) -> Option<&'a Compound> {
    match field(data, key)? {
        Tag::Compound(c) => Some(c),
        _ => None,
    }
}
fn tag_uuid(data: &Compound, key: &str) -> Option<u128> {
    match field(data, key)? {
        Tag::IntArray(v) if v.len() == 4 => Some(v.iter().fold(0u128, |acc, part| (acc << 32) | (*part as u32 as u128))),
        _ => None,
    }
}
fn tag_attribute(data: &Compound, id: &str) -> Option<f64> {
    let Tag::List(list) = field(data, "attributes")? else { return None };
    for t in list.iter() {
        let Tag::Compound(a) = t else { continue };
        if tag_str(a, "id").as_deref() == Some(id) {
            return field(a, "base").and_then(tag_double);
        }
    }
    None
}

/// 参考 Jade 0.1.3：从生物 NBT 提取成长/繁殖/主人/坐骑属性/村民/转化/TNT/物品展示框信息。
fn mob_extra_lines(host: &mut dyn ServerHost, entity_id: u32, kind: &str) -> String {
    let Some(entity) = host.entity(entity_id) else { return String::new() };
    let data = entity.nbt(host).unwrap_or_default();
    let mut out = String::new();
    let ageable = kind != "minecraft:tadpole" && !kind.contains("item")
        && !kind.contains("tnt") && !kind.contains("arrow") && !kind.contains("experience");
    if ageable {
        if let Some(age) = tag_int(field(&data, "Age")) {
            if age < 0 {
                out.push_str(&format!("M 幼年: 约 {} 秒后成年\n", (-age + 19) / 20));
            } else if age > 0 {
                out.push_str(&format!("M 繁殖冷却: 约 {} 秒\n", (age + 19) / 20));
            }
        }
        if tag_int(field(&data, "InLove")).unwrap_or(0) > 0 {
            out.push_str("M 恋爱模式\n");
        }
    }
    if kind == "minecraft:chicken" {
        if let Some(t) = tag_int(field(&data, "EggLayTime")) {
            out.push_str(&format!("M 下个鸡蛋: 约 {} 秒\n", (t + 19) / 20));
        }
    }
    if let Some(id) = tag_uuid(&data, "Owner") {
        let name = host.player(id).and_then(|p| p.name(host)).unwrap_or_else(|| format!("{id:032x}"));
        out.push_str(&format!("M 主人: {name}\n"));
    }
    let speed = tag_attribute(&data, "minecraft:movement_speed");
    let jump = tag_attribute(&data, "minecraft:jump_strength");
    if let Some(s) = speed {
        out.push_str(&format!("M 移动速度: {:.2} 格/秒\n", s * 43.17));
    }
    if let Some(j) = jump {
        let h = -0.181_758_495_2 * j.powi(3) + 3.689_713_992 * j.powi(2) + 2.128_599_134 * j - 0.343_930_367;
        out.push_str(&format!("M 跳跃高度: {:.2} 格\n", h.max(0.0)));
    }
    if let Some(strength) = tag_int(field(&data, "Strength")) {
        out.push_str(&format!("M 羊驼 Strength: {strength}\n"));
    }
    if let Some(v) = tag_compound(&data, "VillagerData") {
        if let Some(prof) = tag_str(v, "profession") {
            if prof != "minecraft:none" {
                out.push_str(&format!("M 职业: {}\n", prof.trim_start_matches("minecraft:")));
            }
        }
        if let Some(level) = tag_int(field(v, "level")) {
            out.push_str(&format!("M 村民等级: {level}\n"));
        }
    }
    if let Some(t) = tag_int(field(&data, "ConversionTime")) {
        if t > 0 {
            out.push_str(&format!("M 转化剩余: 约 {} 秒\n", (t + 19) / 20));
        }
    }
    if kind == "minecraft:tnt" {
        if let Some(fuse) = tag_int(field(&data, "fuse")) {
            out.push_str(&format!("M 引爆倒计时: {:.1} 秒\n", fuse as f64 / 20.0));
        }
    }
    if let Some(item) = tag_compound(&data, "Item") {
        if let Some(id) = tag_str(item, "id") {
            let count = tag_int(field(item, "count")).or_else(|| tag_int(field(item, "Count"))).unwrap_or(1);
            out.push_str(&format!("M 展示物品: {} ×{} {}\n", id, count, ""));
        }
    }
    out
}

/// Build one answer: the question's own line first, then short tagged lines -
/// `K id` a kind, `H hp max` health, `B n` absorption, `A n` armor, `I id
/// count` an item inside (the same id summed across slots), `S text` a state
/// the server words itself. Names are not resolved here: the client speaks
/// the player's language, the server only carries facts.
fn answer(host: &mut dyn ServerHost, player: PlayerRef, ask: &str) -> String {
    let mut reply = String::new();
    // 0.3.2：`w` 是"只要手上总数"的轻问题，四个字一条包，不跟着目标走。
    if ask == "w" {
        if let Some((id, total)) = hand_totals(host, player) {
            reply.push_str(&format!("W {} {}", id, total));
        }
        return reply;
    }
    // 0.5.16：鼠标悬停末影箱物品时，报这个玩家末影箱里的物品（同类合并）。
    if ask == "x" {
        reply.push_str("x\n");
        let slots = player.ender_chest(host);
        push_item_lines(host, slots, &mut reply);
        return reply;
    }
    if let Some(rest) = ask.strip_prefix("b ") {
        let mut parts = rest.split_whitespace();
        let (Some(x), Some(y), Some(z)) = (parts.next(), parts.next(), parts.next()) else {
            return String::new();
        };
        let (Ok(x), Ok(y), Ok(z)) = (x.parse::<i32>(), y.parse::<i32>(), z.parse::<i32>()) else {
            return String::new();
        };
        let Some(level) = player.level(host) else {
            return String::new();
        };
        reply.push_str(ask);
        reply.push('\n');
        if let Some((id, total)) = hand_totals(host, player) {
            reply.push_str(&format!("W {} {}\n", id, total));
        }
        // 手持工具是否达到准星方块要求的采集等级：1 绿勾，0 红叉。
        if let Some(ok) = server_tool_harvests(host, player, [x, y, z]) {
            reply.push_str(&format!("T {}\n", if ok { 1 } else { 0 }));
        }
        // 作物：成长阶段、到下一阶段与到成熟的预计时间（原版随机刻 + 成长速率算的）。
        if crate::crop::lines(host, level, [x, y, z], &mut reply) {
            return reply;
        }
        // 0.5.16：末影箱方块本身没有方块实体物品表，内容在玩家的末影箱里。
        let ender_block = level
            .block_state(host, [x, y, z])
            .map(|state| state.block().id(host) == "minecraft:ender_chest")
            .unwrap_or(false);
        if ender_block {
            let slots = player.ender_chest(host);
        push_item_lines(host, slots, &mut reply);
            return reply;
        }
        // 0.7.0（参考 Jade 的附魔之力 provider）：附魔台看一圈书架。
        // 原版规则就三条：距离 2 的那一圈、上下两层、书架和附魔台中间那格是空气，最多 15。
        let enchanting = level
            .block_state(host, [x, y, z])
            .map(|state| state.block().id(host) == "minecraft:enchanting_table")
            .unwrap_or(false);
        if enchanting {
            reply.push_str(&format!("D 附魔之力: {}\n", enchant_power(host, level, [x, y, z])));
        }
        let Some(be) = host.block_entity_identity(level, [x, y, z]) else {
            return reply;
        };
        let Some(data) = be.data(host) else {
            return reply;
        };
        container_lines(&data, &mut reply);
        return reply;
    }
    if let Some(rest) = ask.strip_prefix("e ") {
        let Ok(id) = rest.trim().parse::<u32>() else {
            return String::new();
        };
        let Some(entity) = host.entity(id) else {
            return String::new();
        };
        reply.push_str(ask);
        reply.push('\n');
        if let Some(kind) = entity.kind(host) {
            reply.push_str("K ");
            reply.push_str(&kind.id(host));
            reply.push('\n');
        }
        if let Some(living) = host.living(entity) {
            if let (Some(health), Some(max)) = (living.health(host), living.max_health(host)) {
                reply.push_str(&format!("H {} {}\n", health, max));
            }
            if let Some(absorption) = living.absorption(host) {
                if absorption > 0.05 {
                    reply.push_str(&format!("B {}\n", absorption));
                }
            }
            let armor = living
                .attribute_value(host, "minecraft:generic.armor")
                .or_else(|| living.attribute_value(host, "minecraft:armor"));
            if let Some(armor) = armor {
                if armor >= 1.0 {
                    reply.push_str(&format!("A {:.0}\n", armor));
                }
            }
            // 0.5.6：这具生物身上的药水效果。客户端读不到别的生物的效果
            // （只有本地玩家那具读得到），所以只能服务端读 `getActiveEffects`
            // 再答回来：`E <注册名> <amplifier> <ticks>` 一行一只，-1 是无时限。
            if let Some(list) = living.effects(host) {
                for effect in list.iter() {
                    reply.push_str(&format!(
                        "E {} {} {}\n",
                        effect.id.id(host),
                        effect.amplifier,
                        effect.duration
                    ));
                }
            }
        }
        let kind = entity.kind(host).map(|k| k.id(host)).unwrap_or_default();
        reply.push_str(&mob_extra_lines(host, entity.id(), &kind));
        return reply;
    }
    String::new()
}

/// A field of a block entity's saved data. NBT keys are Java strings; a few
/// are compared by hand to find `Items` and the furnace's timers whatever
/// generation named them.
fn field<'a>(data: &'a Compound, name: &str) -> Option<&'a Tag> {
    data.iter()
        .find(|(key, _)| key.to_string_lossy() == name)
        .map(|(_, tag)| tag)
}

/// An NBT number whatever width it was saved at.
fn number(tag: Option<&Tag>) -> i64 {
    match tag {
        Some(Tag::Byte(value)) => *value as i64,
        Some(Tag::Short(value)) => *value as i64,
        Some(Tag::Int(value)) => *value as i64,
        Some(Tag::Long(value)) => *value,
        _ => 0,
    }
}

/// What stands inside a container, and a furnace's own state, as tagged lines.
/// The same item in several slots is summed into one line, so a chest reads
/// as its kinds of item, not its slots.
fn container_lines(data: &Compound, reply: &mut String) {
    if let Some(Tag::List(list)) = field(data, "Items").or_else(|| field(data, "items")) {
        let mut merged: Vec<(String, i64, bool)> = Vec::new();
        for entry in list.iter() {
            let Tag::Compound(item) = entry else {
                continue;
            };
            let Some(Tag::String(id)) = field(item, "id").or_else(|| field(item, "ID")) else {
                continue;
            };
            let id = id.to_string_lossy();
            let count = number(field(item, "count").or_else(|| field(item, "Count"))).max(1);
            let foil = nbt_item_foil(item);
            if let Some(sum) = merged
                .iter_mut()
                .find(|(seen, _, seen_foil)| *seen == id && *seen_foil == foil)
            {
                sum.1 += count;
            } else if merged.len() < 27 {
                merged.push((id, count, foil));
            }
        }
        for (id, count, foil) in merged {
            reply.push_str(&format!("I {} {} {}\n", id, count, if foil { 1 } else { 0 }));
        }
    }
    let burn = number(field(data, "BurnTime").or_else(|| field(data, "burn_time")));
    let cook = number(field(data, "CookTime").or_else(|| field(data, "cooking_progress")));
    let total = number(
        field(data, "CookTimeTotal").or_else(|| field(data, "cooking_total_time")),
    );
    if total > 0 {
        let percent = (cook * 100 / total).clamp(0, 100);
        reply.push_str(&format!("S 烧炼中 {}%\n", percent));
        // 熔炉/烟熏炉/高炉的烧炼进度条：与作物共用 P age max 通道。
        reply.push_str(&format!("P {} {}\n", cook.max(0), total));
    } else if burn > 0 {
        reply.push_str("S 燃料燃烧中\n");
    }
    // 0.7.0（参考 Jade 的熔炉 provider）：这块燃料还能烧多久，按剩余刻数换算成秒。
    if burn > 0 {
        reply.push_str(&format!("D 燃料剩余: {} 秒\n", (burn + 19) / 20));
    }
    // 0.6.0（参考 Jade）：酿造台、蜂巢、刷怪笼、唱片机等方块实体补充信息。
    let brew = number(field(data, "BrewTime"));
    if brew > 0 {
        let done = (400 - brew).clamp(0, 400) as f32 / 400.0;
        reply.push_str(&format!("P {:.0} 100\n", done * 100.0));
        reply.push_str(&format!("D 酿造中 {}%
", (done * 100.0).round() as i64));
    }
    if let Some(Tag::List(bees)) = field(data, "bees") {
        reply.push_str(&format!("D 蜜蜂: {} 只\n", bees.len()));
    }
    if let Some(Tag::Compound(spawn)) = field(data, "SpawnData") {
        if let Some(Tag::Compound(ent)) = field(spawn, "entity") {
            if let Some(Tag::String(id)) = field(ent, "id") {
                reply.push_str(&format!("D 刷怪笼: {}\n", id.to_string_lossy()));
            }
        }
    }
    if let Some(Tag::Compound(rec)) = field(data, "RecordItem") {
        if let Some(Tag::String(id)) = field(rec, "id") {
            reply.push_str(&format!("D 唱片: {}\n", id.to_string_lossy()));
        }
    }
}

/// 0.5.16：把 `(槽号, 物品)` 列表按物品 id 合并成 `I <id> <count>` 行。
fn push_item_lines(
    host: &mut dyn ServerHost,
    slots: Option<Vec<(u32, ItemStack)>>,
    reply: &mut String,
) {
    let Some(slots) = slots else { return };
    let mut merged: Vec<(String, i64, bool)> = Vec::new();
    for (_, stack) in slots {
        let id = stack.item().id(host);
        let count = stack.count() as i64;
        let foil = stack_has_foil(&stack);
        if let Some(sum) = merged
            .iter_mut()
            .find(|(seen, _, seen_foil)| *seen == id && *seen_foil == foil)
        {
            sum.1 += count;
        } else if merged.len() < 27 {
            merged.push((id, count, foil));
        }
    }
    for (id, count, foil) in merged {
        reply.push_str(&format!("I {} {} {}\n", id, count, if foil { 1 } else { 0 }));
    }
}

/// 原版 `EnchantingTableBlock.getEnchantmentPower` 的书架计数：距离 2 的那一圈、
/// 上下两层，书架与附魔台之间那格必须是空气，结果按 15 封顶。
fn enchant_power(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3]) -> i32 {
    let is_air = |host: &mut dyn ServerHost, at: [i32; 3]| {
        level
            .block_state(host, at)
            .map(|state| {
                let id = state.block().id(host);
                id == "minecraft:air" || id == "minecraft:cave_air" || id == "minecraft:void_air"
            })
            .unwrap_or(false)
    };
    let mut power = 0;
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            if dx.abs() != 2 && dz.abs() != 2 {
                continue;
            }
            for dy in 0..=1 {
                let shelf = [pos[0] + dx, pos[1] + dy, pos[2] + dz];
                let is_shelf = level
                    .block_state(host, shelf)
                    .map(|state| {
                        let id = state.block().id(host);
                        id == "minecraft:bookshelf" || id == "minecraft:chiseled_bookshelf"
                    })
                    .unwrap_or(false);
                if !is_shelf {
                    continue;
                }
                let between = [pos[0] + dx / 2, pos[1] + dy, pos[2] + dz / 2];
                if is_air(host, between) {
                    power += 1;
                }
            }
        }
    }
    power.min(15)
}

/// The mod a registry id comes from: `minecraft` is the base game, the rest
/// are the usual suspects by their namespace.
fn source_name(id: &str) -> String {
    let namespace = id.split(':').next().unwrap_or("minecraft");
    match namespace {
        "minecraft" => "Minecraft".to_owned(),
        "twilightforest" => "暮色森林".to_owned(),
        "jade" | "wthit" => "方块信息显示".to_owned(),
        "appleskin" => "苹果皮".to_owned(),
        "create" => "机械动力".to_owned(),
        "farmersdelight" => "农夫乐事".to_owned(),
        "supplementaries" => "附属物".to_owned(),
        "waystones" | "waystone" => "传送石碑".to_owned(),
        "biomesoplenty" => "超多生物群系".to_owned(),
        // 这几位是咱自己这一套移植模组，面板上不该只写英文命名空间。
        "equivalent" => "等价交换".to_owned(),
        "avaritia" => "无尽贪婪".to_owned(),
        "mite" => "贝爷生存".to_owned(),
        "enchanting_infuser" => "附魔灌注台".to_owned(),
        "tconstruct" => "匠魂".to_owned(),
        "touhou_little_maid" => "车万女仆".to_owned(),
        "wither_storm" => "凋零风暴".to_owned(),
        "corpse" => "尸体".to_owned(),
        "chunk_dummy" => "区块假人".to_owned(),
        "xminimap" => "小地图".to_owned(),
        "bulk_take" => "一键拿取".to_owned(),
        "refill" => "自动补货".to_owned(),
        "keystrokesmod" => "按键显示".to_owned(),
        "itemphysic" => "物品物理".to_owned(),
        "blockoverlay" => "方块高亮".to_owned(),
        "tweakeroo" => "Tweakeroo".to_owned(),
        other => other.to_owned(),
    }
}

/// A number as a line shows it: 0.6 keeps its decimal, 20 loses it.
fn number_text(value: f32) -> String {
    if (value.fract()).abs() < 0.05 {
        format!("{:.0}", value)
    } else {
        format!("{:.1}", value)
    }
}

/// The tool a block wants, as its own item: the pickaxe its `needs` tags
/// demand - stone takes a wooden pickaxe, iron ore a stone one, diamond ore an
/// iron one - or, for a block no tier gates, the tool its `mineable` tags
/// name, at its wooden tier. None for a block no tool claims.
fn tool_item(host: &dyn Host, id: &str) -> Option<ItemKey> {
    let entry = host.registry_entry("minecraft:block", id)?;
    let has = |tag: &str| host.registry_entry_in_tag(&entry, tag) == Some(true);
    let name = if has("minecraft:needs_diamond_tool") {
        "minecraft:diamond_pickaxe"
    } else if has("minecraft:needs_iron_tool") {
        "minecraft:iron_pickaxe"
    } else if has("minecraft:needs_stone_tool") {
        "minecraft:stone_pickaxe"
    } else if has("minecraft:mineable/pickaxe") {
        "minecraft:wooden_pickaxe"
    } else if has("minecraft:mineable/axe") {
        "minecraft:wooden_axe"
    } else if has("minecraft:mineable/shovel") {
        "minecraft:wooden_shovel"
    } else if has("minecraft:mineable/hoe") {
        "minecraft:wooden_hoe"
    } else if has("minecraft:mineable/shears") {
        "minecraft:shears"
    } else if has("minecraft:mineable/sword") {
        "minecraft:wooden_sword"
    } else {
        return None;
    };
    host.item_key(&Identifier::parse(name).ok()?)
}

/// 服务端：读取玩家主手物品并与准星方块所需工具等级比较。
fn server_tool_harvests(host: &mut dyn ServerHost, player: PlayerRef, pos: [i32; 3]) -> Option<bool> {
    let level = player.level(host)?;
    let block_id = level.block_state(host, pos)?.block().id(host);
    if unbreakable_block(&block_id) {
        return None;
    }
    let entry = host.registry_entry("minecraft:block", &block_id)?;
    let has = |tag: &str| host.registry_entry_in_tag(&entry, tag) == Some(true);
    let need_tier: i32 = if has("minecraft:needs_diamond_tool") { 4 }
        else if has("minecraft:needs_iron_tool") { 3 }
        else if has("minecraft:needs_stone_tool") { 2 }
        else if has("minecraft:mineable/pickaxe") { 1 }
        else { 0 };
    if need_tier == 0 {
        return Some(true);
    }
    let slot = player.selected_slot(host)? as u32;
    let slots = player.inventory_slots(host)?;
    let held = slots.iter().find(|(n, _)| *n == slot).map(|(_, st)| st.item().id(host));
    let held_tier = match held.as_deref() {
        Some(id) if id.contains("netherite_pickaxe") => 5,
        Some(id) if id.contains("diamond_pickaxe") => 4,
        Some(id) if id.contains("iron_pickaxe") => 3,
        Some(id) if id.contains("stone_pickaxe") => 2,
        Some(id) if id.contains("wooden_pickaxe") || id.contains("golden_pickaxe") => 1,
        _ => 0,
    };
    Some(held_tier >= need_tier)
}

/// 原版不可破坏方块：不能显示成“徒手可采”。
fn unbreakable_block(id: &str) -> bool {
    matches!(id,
        "minecraft:bedrock" | "minecraft:barrier" | "minecraft:command_block"
        | "minecraft:chain_command_block" | "minecraft:repeating_command_block"
        | "minecraft:structure_block" | "minecraft:jigsaw" | "minecraft:end_portal_frame"
        | "minecraft:end_portal" | "minecraft:end_gateway" | "minecraft:nether_portal"
        | "minecraft:light" | "minecraft:allow"
        | "minecraft:deny" | "minecraft:border_block" | "minecraft:moving_piston"
    )
}

/// A mob's armor as the player HUD's own armor icons: two points per icon, a
/// half icon for an odd point, at most ten. False when the atlas has neither
/// form of the sprite, so the caller can fall back to plain text.
fn draw_armor(batch: &mut dyn DrawContext, x: f32, y: f32, points: f32) -> bool {
    let icons = ((points / 2.0).ceil() as i32).clamp(0, 10);
    if icons == 0 {
        return true;
    }
    let mut drawn = false;
    for index in 0..icons {
        let left = points - index as f32 * 2.0;
        let icon = if left >= 1.5 { "full" } else { "half" };
        let at = [x + index as f32 * 8.0, y];
        for base in ["gui/sprites/hud/armor", "hud/armor"] {
            let name = format!("{base}_{icon}");
            if batch.sprite(&name, [0.0, 0.0, 9.0, 9.0], [at[0], at[1], 9.0, 9.0], None) {
                drawn = true;
                break;
            }
        }
    }
    drawn
}

/// 一行最多几颗心（原版血量条就是 10 颗 = 20 点）。
const HEARTS_PER_ROW: usize = 10;

/// 0.5.8：生物血量只有两种画法 ——
/// 上限不超过 20（10 颗心）的，按实际剩下的血画心：8 点血就画 4 颗心，奇数点最后
/// 一颗画半颗，不再补一排空壳；上限超过 20 的（铁傀儡、监守者这类），一摞心既画不下
/// 也看不清，直接改画一行数字「当前/上限」，例如 100/100。改数值时白闪一下的提示保留。
#[derive(Clone)]
enum HealthView {
    Hearts { count: usize },
    /// 0.5.9：当前值保持红/白闪，上限（斜杠后的数字）统一画白色。
    Number { hp: String, max: String },
}

/// 一次血量变化之后，红的闪多久（毫秒）。原版挨打是"白心闪一秒"，再生
/// 药水是"一直闪"——这里两边同一个值：答复每 500 ms 来一次，再生每涨一点
/// 就重新点一次，于是整个再生期间都在闪，看着和原版一个意思。
const HEART_FLASH_MS: u64 = 1000;

/// One heart in the player HUD's own sprites: the container underneath, the
/// whole or half fill over it - the white `_blinking` variants when the row
/// is flashing after a hit. If the atlas has no such sprite, it falls back
/// to the drawn heart below.
fn draw_heart(batch: &mut dyn DrawContext, x: f32, y: f32, fill: f32, blink: bool) {
    let flash = if blink { "_blinking" } else { "" };
    for base in ["gui/sprites/hud/heart", "hud/heart"] {
        let container = format!("{base}/container{flash}");
        if batch.sprite(&container, [0.0, 0.0, 9.0, 9.0], [x, y, 9.0, 9.0], None) {
            if fill >= 0.99 {
                let full = format!("{base}/full{flash}");
                batch.sprite(&full, [0.0, 0.0, 9.0, 9.0], [x, y, 9.0, 9.0], None);
            } else if fill >= 0.5 {
                let half = format!("{base}/half{flash}");
                batch.sprite(&half, [0.0, 0.0, 9.0, 9.0], [x, y, 9.0, 9.0], None);
            }
            return;
        }
    }
    pixel_heart(batch, x, y, fill);
}

/// A drawn stand-in for the heart: nine pixels wide, eight tall, the notch
/// at the top and the point at the bottom. `fill` runs 0 to 1 and cuts the
/// heart left to right - whole, half or empty, as health counts down. Only
/// a fallback; the row above prefers the atlas's real sprites.
const HEART_ROWS: [&str; 8] = [
    ".XXX.XXX.",
    "XXXXXXXXX",
    "XXXXXXXXX",
    "XXXXXXXXX",
    ".XXXXXXX.",
    "..XXXXX..",
    "...XXX...",
    "....X....",
];

fn pixel_heart(batch: &mut dyn DrawContext, x: f32, y: f32, fill: f32) {
    const FULL: u32 = 0xFFE2_3B2E;
    const EMPTY: u32 = 0xFF3A_1512;
    let cut = (fill * 9.0).round().clamp(0.0, 9.0);
    for (row, pattern) in HEART_ROWS.iter().enumerate() {
        let bytes = pattern.as_bytes();
        let mut col = 0usize;
        while col < bytes.len() {
            if bytes[col] != b'X' {
                col += 1;
                continue;
            }
            let start = col;
            while col < bytes.len() && bytes[col] == b'X' {
                col += 1;
            }
            let red_end = cut.clamp(start as f32, col as f32);
            if red_end > start as f32 {
                batch.fill(
                    [x + start as f32, y + row as f32, red_end - start as f32, 1.0],
                    FULL,
                );
            }
            if (col as f32) > red_end {
                batch.fill(
                    [x + red_end, y + row as f32, col as f32 - red_end, 1.0],
                    EMPTY,
                );
            }
        }
    }
}

/// Over each frame's GUI: name what the crosshair is on, in a small dark box
/// at the top of the screen - the panel a look-up tooltip is. A screen being
/// open takes the panel off: the world's answer can wait until the menu is
/// gone.
pub fn draw(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    if host.camera().is_none() {
        return;
    }
    if host
        .millis()
        .saturating_sub(SCREEN_SEEN.load(Ordering::Relaxed))
        < SCREEN_QUIET_MS
    {
        return;
    }
    let Some(target) = host.crosshair_target() else {
        return;
    };
    let key = target_key(&target);
    if key.is_empty() {
        return;
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut icon: Option<ItemKey> = None;
    let mut tool_icon: Option<ItemKey> = None;
    let mut tool_ok: Option<bool> = None;
    let mut tool_row: Option<usize> = None;
    let mut source: Option<String> = None;
    let mut hearts: Option<(f32, f32)> = None;
    let mut absorption: f32 = 0.0;
    // 0.5.6：生物的药水效果，服务端答的 `E` 行，一行一只，插在名字下面。
    let mut effects: Vec<Line> = Vec::new();
    // A mob's armor points, drawn as the HUD's own armor icons instead of text.
    let mut armor: Option<f32> = None;
    let mut items: Vec<ItemStack> = Vec::new();
    let mut loose: Vec<String> = Vec::new();
    // 作物进度 0..1：服务端给的 `P age max`，画成面板下的一条细条。
    let mut progress: Option<f32> = None;
    let mut block_pos: Option<[i32; 3]> = None;
    // 参考 Jade 的 core 插件：准星到目标的距离，底部单独一行。
    let mut distance: Option<f32> = None;
    match &target {
        CrosshairTarget::Block { pos, state, .. } => {
            block_pos = Some([pos.x, pos.y, pos.z]);
            let block = state.block();
            let id = block.id(host);
            let item = host.block_item(block);
            icon = item;
            let name = item
                .map(|item| host.hover_name(&ItemStack::of(item)))
                .filter(|name| !name.is_empty())
                .or_else(|| host.translate(&format!("block.{id}")))
                .unwrap_or_else(|| id.clone());
            lines.push((name, 0xFFFF_FFFF));
            // The tool as its own icon beside a short label; a block no tool
            // claims says so instead.
            if unbreakable_block(&id) {
                lines.push(("无法破坏".to_owned(), 0xFFFF_7777));
            } else {
                match tool_item(host, &id) {
                    Some(item) => {
                        tool_row = Some(lines.len());
                        lines.push(("推荐: ".to_owned(), 0xFFCC_DDCC));
                        tool_icon = Some(item);
                    }
                    None => lines.push(("徒手可采".to_owned(), 0xFFCC_DDCC)),
                }
            }
            // The source goes last: the panel reads name, tool, then where it
            // comes from, as a look-up card does.
            source = Some(source_name(&id));
            // 参考 Jade 的 vanilla 插件：红石线、中继器、比较器、音符盒、蜂箱、
            // 堆肥桶、炼药锅这些方块的信息都在方块状态里，客户端自己就能读，
            // 不必绕服务端；「方块状态」「注册名称」是 Jade 调试插件那两项，默认关。
            let details = host.setting_bool("blockdetails").unwrap_or(true);
            let states = host.setting_bool("blockstates").unwrap_or(false);
            let registry = host.setting_bool("registryname").unwrap_or(false);
            for extra in crate::inspect::lines(host, *state, details, states, registry) {
                lines.push((extra, 0xFF9F_D8FF));
            }
            // 距离：从眼睛到方块中心的直线距离，和 Jade 一样按格算。
            distance = host.camera().map(|camera| {
                let eye = [
                    camera.position[0],
                    camera.position[1] + f64::from(camera.eye_height),
                    camera.position[2],
                ];
                let dx = eye[0] - (f64::from(pos.x) + 0.5);
                let dy = eye[1] - (f64::from(pos.y) + 0.5);
                let dz = eye[2] - (f64::from(pos.z) + 0.5);
                (dx * dx + dy * dy + dz * dz).sqrt() as f32
            });
        }
        CrosshairTarget::Entity { entity, .. } => {
            let name = entity
                .name(host)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "未知生物".to_owned());
            lines.push((name, 0xFFFF_FFFF));
            if let Some(kind) = entity.kind(host) {
                source = Some(source_name(&kind.id(host)));
            }
            // 距离：眼睛到实体身位中心的直线距离。
            if let (Some(camera), Some(at)) = (host.camera(), entity.position(host)) {
                let eye = [
                    camera.position[0],
                    camera.position[1] + f64::from(camera.eye_height),
                    camera.position[2],
                ];
                let dx = eye[0] - at[0];
                let dy = eye[1] - (at[1] + 0.5);
                let dz = eye[2] - at[2];
                distance = Some((dx * dx + dy * dy + dz * dz).sqrt() as f32);
            }
            if let Some(living) = host.living(*entity) {
                if let (Some(health), Some(max)) = (living.health(host), living.max_health(host)) {
                    hearts = Some((health, max));
                }
                if let Some(absorbed) = living.absorption(host) {
                    absorption = absorbed;
                }
            }
        }
        _ => return,
    }
    // The server's facts, only for the target they were asked about: an
    // answer for something the crosshair has already left is dropped. What
    // only the server can see wins - a mob's health and armor live there.
    if let Some(cache) = lock(&CACHE).clone() {
        let mut rows = cache.split('\n');
        if rows.next() == Some(key.as_str()) {
            for row in rows {
                if let Some(rest) = row.strip_prefix("I ") {
                    if let Some((id, count, foil)) = parse_item_line(rest) {
                        let resolved = Identifier::parse(&id)
                            .ok()
                            .and_then(|ident| host.item_key(&ident));
                        if let Some(item) = resolved {
                            items.push(preview_stack(host, item, foil, count));
                        } else {
                            loose.push(format!("{}×{}", id, count));
                        }
                    }
                } else if let Some(text) = row.strip_prefix("S ") {
                    lines.push((text.to_owned(), 0xFFFF_CC66));
                } else if let Some(flag) = row.strip_prefix("T ") {
                    tool_ok = Some(flag.trim() == "1");
                } else if let Some(text) = row.strip_prefix("D ") {
                    if host.setting_bool("blockdetails").unwrap_or(true) {
                        lines.push((text.to_owned(), 0xFF9FD8FF));
                    }
                } else if let Some(text) = row.strip_prefix("M ") {
                    if host.setting_bool("mobdetails").unwrap_or(true) {
                        lines.push((text.to_owned(), 0xFF9FD8FF));
                    }
                } else if let Some(pair) = row.strip_prefix("P ") {
                    let mut parts = pair.split_whitespace();
                    if let (Some(age), Some(max)) = (parts.next(), parts.next()) {
                        if let (Ok(age), Ok(max)) = (age.parse::<f32>(), max.parse::<f32>()) {
                            if max > 0.0 {
                                progress = Some((age / max).clamp(0.0, 1.0));
                            }
                        }
                    }
                } else if let Some(health) = row.strip_prefix("H ") {
                    let mut pair = health.split_whitespace();
                    if let (Some(hp), Some(max)) = (pair.next(), pair.next()) {
                        if let (Ok(hp), Ok(max)) = (hp.parse::<f32>(), max.parse::<f32>()) {
                            hearts = Some((hp, max));
                        }
                    }
                } else if let Some(value) = row.strip_prefix("B ") {
                    if let Ok(absorbed) = value.parse::<f32>() {
                        absorption = absorbed;
                    }
                } else if let Some(points) = row.strip_prefix("A ") {
                    if let Ok(points) = points.parse::<f32>() {
                        armor = Some(points);
                    }
                } else if let Some(kind) = row.strip_prefix("K ") {
                    if source.is_none() {
                        source = Some(source_name(kind));
                    }
                } else if let Some(spec) = row.strip_prefix("E ") {
                    // `注册名 amplifier ticks`：名字由这边的 effects 模块译成中文简写。
                    let mut parts = spec.split_whitespace();
                    let (Some(name), Some(amplifier), Some(ticks)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let (Ok(amplifier), Ok(ticks)) = (amplifier.parse::<i32>(), ticks.parse::<i32>())
                    else {
                        continue;
                    };
                    effects.push(crate::effects::line(name, amplifier, ticks));
                }
            }
        }
    }
    // 药水效果紧跟着名字那一行走，才有"这是谁身上的"这层关系；名字永远是第一行。
    // 最多八行：一瓶女巫汤也就五六条，再多面板就长得不像个小卡片了。
    if !effects.is_empty() && host.setting_bool("mobeffects").unwrap_or(true) {
        let tail = lines.split_off(lines.len().min(1));
        lines.extend(effects.into_iter().take(8));
        lines.extend(tail);
    }
    for text in loose {
        lines.push((text, 0xFFAA_AAAA));
    }
    if absorption > 0.05 {
        lines.push((format!("吸收: +{}", number_text(absorption)), 0xFFFF_CC33));
    }
    // The row's flash: vanilla whitens the hearts for about a second after a
    // hit, and blinks them the same way while regeneration keeps topping them
    // up; here any change in health since the last look does it - a drop for a
    // hit, a rise for a heal - blinking between the vanilla full and
    // full_blinking sprites. 0.5.7: a healing mob animates too, so a regen
    // potion is visible instead of the row silently filling.
    let now = host.millis();
    let flash = match hearts {
        Some((health, _)) => {
            let mut watch = lock(&HP_WATCH);
            let flashing = match watch.as_mut() {
                Some((seen, last, until)) if *seen == key => {
                    if health < *last - 0.01 || health > *last + 0.01 {
                        *until = now + HEART_FLASH_MS;
                    }
                    *last = health;
                    now < *until
                }
                _ => {
                    *watch = Some((key.clone(), health, 0));
                    false
                }
            };
            drop(watch);
            flashing && (now / 150) % 2 == 0
        }
        None => false,
    };
    // The box: vanilla's own tooltip panel (TooltipRenderUtil), not a box of
    // its own. The pack's tooltip/background and tooltip/frame sprites are
    // nine-sliced MARGIN pixels out from the contents, so a pack that reskins
    // tooltips reskins this too, and the frame keeps the vanilla purple.
    const LINE_H: f32 = 10.0;
    const CELL: f32 = 22.0;
    const MARGIN: f32 = 12.0;
    let gui = event.batch.size();
    let icon_w = if icon.is_some() { 14.0 } else { 0.0 };
    let mut widest = 0.0f32;
    for (index, (text, _)) in lines.iter().enumerate() {
        let mut row = event.batch.text_width(text);
        if tool_row == Some(index) {
            row += 14.0;
        }
        widest = widest.max(row);
    }
    if let Some(source) = &source {
        widest = widest.max(event.batch.text_width(source));
    }
    // 距离：Jade 把它排在面板底下，紧挨来源那一行。
    let distance_text: Option<String> = if host.setting_bool("distance").unwrap_or(true) {
        distance.map(|meters| format!("距离 {meters:.1} 米"))
    } else {
        None
    };
    if let Some(text) = &distance_text {
        widest = widest.max(event.batch.text_width(text));
    }
    // 血量条：一行 10 颗心 = 20 点。max 超过 20 就往上再叠一行，
    // 每行往上错开 HEART_ROW_STEP（半颗心高），一摞半叠加的心。
    // 每颗心固定 2 点，所以第 n 行就是第 20n..20n+20 点那段血。
    let health_view: Option<HealthView> = match hearts {
        Some((hp, max)) if max > 20.0 => Some(HealthView::Number {
            hp: number_text(hp),
            max: number_text(max),
        }),
        Some((hp, _)) => {
            let hp = hp.max(0.0);
            let count = ((hp / 2.0).ceil() as usize).clamp(0, HEARTS_PER_ROW);
            Some(HealthView::Hearts { count })
        }
        None => None,
    };
    let hearts_width = match &health_view {
        Some(HealthView::Hearts { count }) => *count as f32 * 8.0 + 1.0,
        Some(HealthView::Number { hp, max }) => {
            event.batch.text_width(hp) + event.batch.text_width("/") + event.batch.text_width(max)
        }
        None => 0.0,
    };
    // Armor: one icon per two points, half an icon for an odd point, as the player HUD shows it.
    let armor_points = armor.unwrap_or(0.0).max(0.0);
    let armor_icons = ((armor_points / 2.0).ceil() as i32).clamp(0, 10);
    let armor_width = armor_icons as f32 * 8.0 + 1.0;
    let grid_cols = items.len().min(9);
    let grid_rows = items.len().div_ceil(9);
    let grid_width = grid_cols as f32 * CELL;
    let grid_height = grid_rows as f32 * CELL;
    let body = widest
        .max(hearts_width)
        .max(if armor_icons > 0 { armor_width } else { 0.0 })
        .max(grid_width)
        + icon_w;
    let source_h = if source.is_some() { LINE_H } else { 0.0 };
    let distance_h = if distance_text.is_some() { LINE_H } else { 0.0 };
    let mine_progress: Option<f32> = match block_pos {
        Some(pos) => {
            let m = lock(&MINING);
            match *m {
                Some((mp, val, at)) if mp == pos && now.saturating_sub(at) < 1500 => Some(val),
                _ => None,
            }
        }
        None => None,
    };
    // 0.7.2：挖掘进度条。Jade 的 BreakingProgressProvider 挖方块时在面板底部画一条
    // 进度；没在挖就把作物成长阶段、熔炉烧炼进度（服务端 `P age max` 那行）画在同一个
    // 位置，一条条子两用。
    let bar_value: Option<f32> = mine_progress.or(progress).map(|value| value.clamp(0.0, 1.0));
    let bar_h = if bar_value.is_some() { 8.0 } else { 0.0 };
    let mut height = lines.len().max(1) as f32 * LINE_H + source_h + distance_h;
    if armor_icons > 0 {
        height += 10.0;
    }
    if health_view.is_some() {
        height += 10.0;
    }
    height += grid_height;
    height += bar_h;

    let x = ((gui[0] - (body + MARGIN * 2.0)) * 0.5).max(0.0) + MARGIN;
    let y = 6.0 + MARGIN;
    let frame = [x - MARGIN, y - MARGIN, body + MARGIN * 2.0, height + MARGIN * 2.0];
    event
        .batch
        .gui_nine_slice("gui/sprites/tooltip/background", frame, 0xFFFF_FFFF);
    event
        .batch
        .gui_nine_slice("gui/sprites/tooltip/frame", frame, 0xFFFF_FFFF);
    if let Some(item) = icon {
        event.batch.item(item, [x, y], 12.0);
    }
    for (index, (text, color)) in lines.iter().enumerate() {
        let tx = x + icon_w;
        let ty = y + index as f32 * LINE_H;
        event.batch.text(text, [tx, ty], *color, true);
        if tool_row == Some(index) {
            if let Some(item) = tool_icon {
                let after = tx + event.batch.text_width(text);
                event.batch.item(item, [after, ty - 2.0], 12.0);
            }
        }
    }
    let mut cursor = y + lines.len() as f32 * LINE_H;
    // Armor sits above the hearts, the order the player HUD uses. A pack without
    // the armor sprites falls back to the plain number on one line.
    if armor_icons > 0 {
        if !draw_armor(event.batch, x, cursor, armor_points) {
            let label = format!("护甲 {}", armor_points.round() as i64);
            event.batch.text(&label, [x, cursor], 0xFFCC_DDCC, true);
        }
        cursor += 10.0;
    }
    if let Some(view) = &health_view {
        match view {
            HealthView::Hearts { count } => {
                if let Some((health, _max)) = hearts {
                    // 只画实际剩下的心：每颗 2 点，第 i 颗吃下 2i..2i+2 点那一段，
                    // 最后不足 2 点（奇数点）就是半颗。
                    for i in 0..*count {
                        let fill = ((health - i as f32 * 2.0) / 2.0).clamp(0.0, 1.0);
                        draw_heart(event.batch, x + i as f32 * 8.0, cursor, fill, flash);
                    }
                }
            }
            HealthView::Number { hp, max } => {
                // 当前值红/白闪（沿用心的提示），上限数字统一白色。
                let hp_color = if flash { 0xFFFF_FFFF } else { 0xFFFF_6A4A };
                event.batch.text(hp, [x, cursor], hp_color, true);
                let slash_x = x + event.batch.text_width(hp);
                event.batch.text("/", [slash_x, cursor], 0xFFFF_FFFF, true);
                let max_x = slash_x + event.batch.text_width("/");
                event.batch.text(max, [max_x, cursor], 0xFFFF_FFFF, true);
            }
        }
        cursor += 10.0;
    }
    // 距离（参考 Jade）：排在来源上方，独立一行，颜色和方块详情一致。
    if let Some(text) = &distance_text {
        event.batch.text(text, [x, cursor], 0xFF9F_D8FF, true);
        cursor += LINE_H;
    }
    // 来源（Minecraft/模组名）放到血量下方，和血量交换位置。
    if let Some(source) = &source {
        event.batch.text(source, [x, cursor], 0xFF7F_7FFF, true);
        cursor += LINE_H;
    }
    for (index, stack) in items.iter().enumerate() {
        let gx = x + (index % 9) as f32 * CELL;
        let gy = cursor + (index / 9) as f32 * CELL;
        event.batch.item_stack(stack, [gx, gy], 18.0);
        let count = stack.count();
        if count > 1 {
            let label = count.to_string();
            let lx = (gx + 18.0 - event.batch.text_width(&label)).max(gx - 2.0);
            event.batch.text(&label, [lx, gy + 10.0], 0xFFFF_FFFF, true);
        }
    }
    cursor += grid_height;
    // 进度条：底槽 + 填充，宽度跟面板内容一样宽。挖掘时就是这块方块被挖掉的比例，
    // 平时是作物成长 / 熔炉烧炼的进度。
    if let Some(value) = bar_value {
        let bar_y = cursor + 3.0;
        let bar_w = body.max(40.0);
        event.batch.fill([x, bar_y, bar_w, 4.0], 0x9900_0000);
        let filled = (bar_w * value).max(1.0);
        event.batch.fill([x, bar_y, filled, 4.0], 0xFF7E_D96B);
        cursor += 8.0;
    }
    let _ = cursor;
}
