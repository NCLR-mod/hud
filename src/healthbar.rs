//! 屏幕正下方那一条：原版红心。
//!
//! 走的是 `health_hud` 钩子。它的契约是"替换"：只要这个 mod 返回了 `Some(draws)`，
//! 这一帧的护甲、红心、饥饿、氧气四排就全由返回的指令画出来，原版那四排不会再画。
//! 代价是四排都得自己给，所以下面把护甲、红心、饥饿、氧气都按原版的九宫格和坐标画。
//!
//! 0.5.11：不再自绘那条黑底红条 + 数字的"血条"了，红心这一排用原版的样式：
//! `hud/heart/*` 贴图，壳 + 整颗/半颗心，中毒/凋零/冰冻换色，伤害吸收是金心，
//! 残血（≤4 点）整排抖动，回血时心脏上浮两像素，掉血/回血闪白（`_blinking`）。
//! 数值与顺序照搬引擎 `hud_layout.rs::HealthHud::layout`。
//!
//! 0.5.15：余数心改用金苹果的「金心」贴图（`hud/heart/absorbing_*`，原版伤害吸收那张）。
//! 0.5.14：加设置 `healthstyle`（血条样式）：「原版」= 不压缩、照原版叠行；「模组样式」
//! = 一行 + ×N + 异色余数心（默认）。余数心在生命恢复时也和底下红心同一列一起上下跳。
//! 0.5.13：余数心不再用冰冻心的蓝紫贴图；0.5.12 起改用另一种颜色覆盖在最左几颗红心上。
//! 0.5.12：血量上限超过 20（10 颗心）时不再按原版叠出好几行心挡屏幕，压缩成一行：
//! 一行 10 颗满心，后方写「×N」（满行的倍数，N≥2 才写），除不尽的余数用另一种颜色
//! 的心（药水心的黄绿；底色已经是药水着色时改用凋零心的黑灰）覆盖在红心上。
//! 金苹果的伤害吸收心照原版排在这一排的生命值心之后（也就是上方一行）。
//! 上限不超过 20 时仍是原版那一行，完全不变。
//!
//! 护甲那一排仍是按材质上色的原版盾牌图标（0.5.1/0.5.4），只是位置跟着原版的行数走。

use mod_api::client::hud_layout::{Blend, HeartKind};
use mod_api::{ClientHost, GuiDraw, HealthInputs, Text};
use std::sync::{LazyLock, Mutex};

fn ceil(v: f32) -> i32 {
    v.ceil() as i32
}

fn sprite(name: &'static str, x: i32, y: i32) -> GuiDraw {
    tinted(name, x, y, 0xFFFF_FFFF)
}

/// 同一张原版贴图，乘上一个颜色：护甲那一排靠这个染成材质色。
fn tinted(name: &'static str, x: i32, y: i32, color: u32) -> GuiDraw {
    boxed(name, x, y, 9, 9, color)
}

/// 同一张原版贴图，按任意大小和颜色画。
fn boxed(name: &'static str, x: i32, y: i32, w: i32, h: i32, color: u32) -> GuiDraw {
    GuiDraw::Sprite {
        sprite: std::borrow::Cow::Borrowed(name),
        x,
        y,
        w,
        h,
        region: None,
        color,
        blend: Blend::Textured,
    }
}

/// `java.util.Random` 的同款实现：原版那排心的残血抖动和回血上浮都按 tick 从这里取值。
struct LegacyRandom {
    state: u64,
}

impl LegacyRandom {
    const MULTIPLIER: u64 = 0x5_deec_e66d;
    const MASK: u64 = (1 << 48) - 1;

    fn new(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ Self::MULTIPLIER) & Self::MASK,
        }
    }

    fn bits(&mut self, count: u32) -> i32 {
        self.state = self
            .state
            .wrapping_mul(Self::MULTIPLIER)
            .wrapping_add(11)
            & Self::MASK;
        (self.state >> (48 - count)) as i32
    }

    fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        if bound & (bound - 1) == 0 {
            return ((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32;
        }
        loop {
            let bits = self.bits(31);
            let value = bits % bound;
            // Java 的有符号溢出是这套拒绝规则的一部分。
            if bits.wrapping_sub(value).wrapping_add(bound - 1) >= 0 {
                return value;
            }
        }
    }
}

/// 闪白用到的几个数值，和原版 `Hud` 的 `lastHealth` / `displayHealth` /
/// `lastHealthTime` / `healthBlinkTime` 一一对应：掉血闪 20 tick，回血闪 10 tick，
/// 数值延迟 1 秒才追上（残血被一口气打空时心是一颗颗掉的）。
#[derive(Default)]
struct BlinkState {
    last_health: i32,
    display_health: i32,
    last_health_time: i64,
    health_blink_time: i64,
}

static BLINK: LazyLock<Mutex<BlinkState>> = LazyLock::new(|| Mutex::new(BlinkState::default()));

fn lock_blink() -> std::sync::MutexGuard<'static, BlinkState> {
    BLINK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// 原版 `Hud.HeartType` 的贴图表：每张 8 项 = [整颗, 整颗闪, 半颗, 半颗闪] × [普通, 硬核]。
const HEART_CONTAINER: [&str; 8] = [
    "hud/heart/container",
    "hud/heart/container_blinking",
    "hud/heart/container",
    "hud/heart/container_blinking",
    "hud/heart/container_hardcore",
    "hud/heart/container_hardcore_blinking",
    "hud/heart/container_hardcore",
    "hud/heart/container_hardcore_blinking",
];
const HEART_ABSORBING: [&str; 8] = [
    "hud/heart/absorbing_full",
    "hud/heart/absorbing_full_blinking",
    "hud/heart/absorbing_half",
    "hud/heart/absorbing_half_blinking",
    "hud/heart/absorbing_hardcore_full",
    "hud/heart/absorbing_hardcore_full_blinking",
    "hud/heart/absorbing_hardcore_half",
    "hud/heart/absorbing_hardcore_half_blinking",
];
const HEART_NORMAL: [&str; 8] = [
    "hud/heart/full",
    "hud/heart/full_blinking",
    "hud/heart/half",
    "hud/heart/half_blinking",
    "hud/heart/hardcore_full",
    "hud/heart/hardcore_full_blinking",
    "hud/heart/hardcore_half",
    "hud/heart/hardcore_half_blinking",
];
const HEART_POISONED: [&str; 8] = [
    "hud/heart/poisoned_full",
    "hud/heart/poisoned_full_blinking",
    "hud/heart/poisoned_half",
    "hud/heart/poisoned_half_blinking",
    "hud/heart/poisoned_hardcore_full",
    "hud/heart/poisoned_hardcore_full_blinking",
    "hud/heart/poisoned_hardcore_half",
    "hud/heart/poisoned_hardcore_half_blinking",
];
const HEART_WITHERED: [&str; 8] = [
    "hud/heart/withered_full",
    "hud/heart/withered_full_blinking",
    "hud/heart/withered_half",
    "hud/heart/withered_half_blinking",
    "hud/heart/withered_hardcore_full",
    "hud/heart/withered_hardcore_full_blinking",
    "hud/heart/withered_hardcore_half",
    "hud/heart/withered_hardcore_half_blinking",
];
const HEART_FROZEN: [&str; 8] = [
    "hud/heart/frozen_full",
    "hud/heart/frozen_full_blinking",
    "hud/heart/frozen_half",
    "hud/heart/frozen_half_blinking",
    "hud/heart/frozen_hardcore_full",
    "hud/heart/frozen_hardcore_full_blinking",
    "hud/heart/frozen_hardcore_half",
    "hud/heart/frozen_hardcore_half_blinking",
];

/// 原版 `Hud.HeartType`：`kind = None` 是空心壳，`absorbing` 是伤害吸收的金心。
fn heart(
    kind: Option<HeartKind>,
    absorbing: bool,
    hardcore: bool,
    half: bool,
    blink: bool,
) -> &'static str {
    let table = match (kind, absorbing) {
        (None, _) => &HEART_CONTAINER,
        (_, true) => &HEART_ABSORBING,
        (Some(HeartKind::Normal), _) => &HEART_NORMAL,
        (Some(HeartKind::Poisoned), _) => &HEART_POISONED,
        (Some(HeartKind::Withered), _) => &HEART_WITHERED,
        (Some(HeartKind::Frozen), _) => &HEART_FROZEN,
    };
    table[usize::from(hardcore) * 4 + usize::from(half) * 2 + usize::from(blink)]
}

/// 这一帧的四排。
pub fn draw(host: &mut dyn ClientHost, i: &HealthInputs, wi: i32, hi: i32) -> Vec<GuiDraw> {
    let mut out = Vec::with_capacity(64);
    let (x_left, x_right, y_base) = (wi / 2 - 91, wi / 2 + 91, hi - 39);

    // 闪白状态机，照搬原版 Hud：先判本帧是否在闪，再记下这次掉血/回血。
    let tick = i64::from(i.tick);
    let current = ceil(i.health);
    let (blink, old) = {
        let mut s = lock_blink();
        let blink = s.health_blink_time > tick && (s.health_blink_time - tick) / 3 % 2 == 1;
        if current < s.last_health && i.damage_cooldown {
            s.last_health_time = i.millis;
            s.health_blink_time = tick + 20;
        } else if current > s.last_health && i.damage_cooldown {
            s.last_health_time = i.millis;
            s.health_blink_time = tick + 10;
        }
        if i.millis - s.last_health_time > 1000 {
            s.display_health = current;
            s.last_health_time = i.millis;
        }
        s.last_health = current;
        (blink, s.display_health)
    };

    let mut random = LegacyRandom::new(i64::from(i.tick.wrapping_mul(312_871)));
    let mut next = |bound: i32| random.next_int_bound(bound);

    let max_health = i.max_health.max(old.max(current) as f32);
    let absorption = ceil(i.absorption);
    // 0.5.14：设置 `healthstyle` 选血条样式 —— 0 = 原版（不压缩、照原版叠行），
    // 1 = 模组样式（压缩成一行 + ×N + 异色余数心，默认）。原版样式下上限超过 20 点
    // 也和原版一样每 20 点多叠一行往上排，其余（状态着色、闪白、抖动等）两种样式一致。
    // 0.6.6：强制启用折叠血条（设置值异常/丢失时仍保持折叠与异色余数心）。
    let mod_style = true;
    // 0.5.12：模组样式下上限超过 20 点就压缩成一行 10 个壳；否则和原版一样
    // 壳数 = ceil(max_health / 2)。
    let compressed = mod_style && max_health > 20.0;
    let containers = if compressed {
        10
    } else {
        ceil(max_health / 2.0)
    };
    let absorb_containers = ceil(absorption as f32 / 2.0);
    let rows = if compressed {
        // 一行生命值 + 伤害吸收接着排在后面的行
        (containers + absorb_containers + 9) / 10
    } else {
        ceil((max_health + absorption as f32) / 2.0 / 10.0)
    };
    let row_height = (10 - (rows - 2)).max(3);
    let mut y_air = y_base - 10;
    let offset_index = if i.regeneration {
        // 压缩时按显示出来的 10 颗心循环（和 20 点上限时的 25 同节奏）。
        i.tick % if compressed { 25 } else { ceil(max_health + 5.0) }
    } else {
        -1
    };

    // 护甲：原版 `hud/armor_*` 一排，位置跟着血量+吸收的行数走（原版的行高）；
    // 一颗一颗按"给它点数的那一件"的材质上色。
    // 头→胸→腿→靴的点数依次铺满 20 点，所以钻石头（3 点）+ 铁胸（6 点）就是前 4 颗半
    // 青、后面白；空壳照旧不染。上色两步：先原样画一遍保住明暗与金属高光，再用同一张图
    // 罩一层六成不透明的材质色。附魔不做任何光效。
    let pieces = crate::armor::pieces(host);
    let elytra_colour = pieces.iter().find(|p| p.elytra).map(|p| p.colour);
    if i.armor > 0 || elytra_colour.is_some() {
        let mut ramp: Vec<u32> = Vec::with_capacity(20);
        for piece in &pieces {
            for _ in 0..piece.points {
                ramp.push(piece.colour);
            }
        }
        // 0.6.7：材质色罩层提高到 75% 不透明，让钻青/金/绿等一眼可辨。
        let wash = 0xFF_000000;
        let y = y_base - (rows - 1) * row_height - 10;
        for n in 0..10 {
            let x = x_left + (n as i32) * 8;
            let low = n * 2;
            let high = low + 1;
            let (name, mark) = if high < i.armor {
                ("hud/armor_full", ramp.get(high as usize).copied())
            } else if high == i.armor {
                ("hud/armor_half", ramp.get(low as usize).copied())
            } else {
                ("hud/armor_empty", None)
            };
            match mark {
                Some(colour) => {
                    out.push(tinted(name, x, y, 0xFFFF_FFFF));
                    out.push(tinted(name, x, y, wash | (colour & 0x00FF_FFFF)));
                }
                None => out.push(tinted(name, x, y, 0xFFFF_FFFF)),
            }
        }
    }

    // 0.6.7：鞘翅 0 护甲值也要显示 —— 在护甲排右侧补一颗亮紫色图标。
    if let Some(colour) = elytra_colour {
        let occupied = ((i.armor.max(0) + 1) / 2) as usize;
        let n = occupied.min(10);
        let x = x_left + (n as i32) * 8;
        let y = y_base - (rows - 1) * row_height - 10;
        out.push(tinted("hud/armor_full", x, y, 0xFFFF_FFFF));
        out.push(tinted("hud/armor_full", x, y, 0xFF00_0000 | (colour & 0x00FF_FFFF)));
    }
    // 红心：原版样式。先铺壳，再盖血；吸收是壳上叠的金心；残血（≤4 点）整排按 tick
    // 上下抖 0~1 像素；回血时心脏上浮 2 像素；掉血那一刻闪 `_blinking` 贴图。
    let filled = (current.max(0) + 1) / 2;
    if compressed {
        // 0.5.12：压缩成一行 —— 10 个壳、10 颗满心，×N 在行尾，余数心用另一种颜色
        // 盖在最左边几颗红心上。生命恢复的上浮动画（offset_index）抬起这一列；
        // 余数心 0.5.14 起也跟着同一列一起跳，不再只有底下那层动。
        for col in 0..10 {
            let x = x_left + col * 8;
            let mut y = y_base;
            if current + absorption <= 4 {
                y += next(2);
            }
            if col == offset_index {
                y -= 2;
            }
            out.push(sprite(
                heart(None, false, i.hardcore, false, blink),
                x,
                y,
            ));
            let halves = col * 2;
            if filled > 10 {
                // 超过一行：这一排底全是满心（状态着色照旧），余数在下面叠。
                out.push(sprite(
                    heart(Some(i.kind), false, i.hardcore, false, blink),
                    x,
                    y,
                ));
            } else {
                // 不超过一行：照原版逐格填，整颗/半颗、闪白都同原版。
                if blink && halves < old {
                    out.push(sprite(
                        heart(Some(i.kind), false, i.hardcore, halves + 1 == old, true),
                        x,
                        y,
                    ));
                }
                if halves < current {
                    out.push(sprite(
                        heart(Some(i.kind), false, i.hardcore, halves + 1 == current, false),
                        x,
                        y,
                    ));
                }
            }
        }
        if filled > 10 {
            let n = filled / 10;
            let r = filled % 10;
            // 余数心覆盖的血量点：rem 在 1..=19，第 j 颗在 rem == 2j+1 时是半颗。
            // 0.5.15：余数心直接用金苹果那张金心（原版 absorbing 贴图）。
            let rem = current - n * 20;
            for j in 0..r {
                let x = x_left + j * 8;
                let half = rem == j * 2 + 1;
                // 0.5.14：生命恢复时和底下那一列红心一起上浮两像素（同一列同步跳）。
                let mut y = y_base;
                if j == offset_index {
                    y -= 2;
                }
                out.push(sprite(
                    heart(Some(i.kind), true, i.hardcore, half, blink),
                    x,
                    y,
                ));
            }
            if n >= 2 {
                out.push(GuiDraw::Text {
                    text: Text::literal(format!("×{}", n)),
                    x: x_left + 83,
                    y: y_base + 1,
                    color: 0xFFFF_FFFF,
                    shadow: true,
                });
            }
        }
        // 伤害吸收（金苹果）的心：照原版排在生命值那一排之后，也就是它上面一行。
        for k in 0..absorb_containers {
            let cell = containers + k;
            let (row, column) = (cell / 10, cell % 10);
            let x = x_left + column * 8;
            let y = y_base - row * row_height;
            out.push(sprite(
                heart(None, false, i.hardcore, false, blink),
                x,
                y,
            ));
            let ah = k * 2;
            if ah < absorption {
                let withered = i.kind == HeartKind::Withered;
                out.push(sprite(
                    heart(Some(i.kind), !withered, i.hardcore, ah + 1 == absorption, false),
                    x,
                    y,
                ));
            }
        }
    } else {
        // 原版一行（上限 ≤ 20）：整段照搬原版布局。
        for c in (0..containers + absorb_containers).rev() {
            let (row, column) = (c / 10, c % 10);
            let x = x_left + column * 8;
            let mut y = y_base - row * row_height;
            if current + absorption <= 4 {
                y += next(2);
            }
            if c < containers && c == offset_index {
                y -= 2;
            }
            out.push(sprite(
                heart(None, false, i.hardcore, false, blink),
                x,
                y,
            ));
            let halves = c * 2;
            if c >= containers {
                let ah = halves - containers * 2;
                if ah < absorption {
                    let withered = i.kind == HeartKind::Withered;
                    out.push(sprite(
                        heart(Some(i.kind), !withered, i.hardcore, ah + 1 == absorption, false),
                        x,
                        y,
                    ));
                }
            }
            if blink && halves < old {
                out.push(sprite(
                    heart(Some(i.kind), false, i.hardcore, halves + 1 == old, true),
                    x,
                    y,
                ));
            }
            if halves < current {
                out.push(sprite(
                    heart(Some(i.kind), false, i.hardcore, halves + 1 == current, false),
                    x,
                    y,
                ));
            }
        }
    }

    // 饥饿：坐着生物时不画（原版那里画坐骑血量，这里从简）。
    // 饱和度掉光时整排会按 tick 抖 1 像素，和原版一样。
    if i.vehicle_hearts == 0 {
        let (empty, half, full) = if i.hunger {
            (
                "hud/food_empty_hunger",
                "hud/food_half_hunger",
                "hud/food_full_hunger",
            )
        } else {
            ("hud/food_empty", "hud/food_half", "hud/food_full")
        };
        for n in 0..10 {
            let mut y = y_base;
            if i.saturation <= 0.0 && i.tick % (i.food * 3 + 1) == 0 {
                y += next(3) - 1;
            }
            let x = x_right - n * 8 - 9;
            out.push(sprite(empty, x, y));
            if n * 2 + 1 < i.food {
                out.push(sprite(full, x, y));
            }
            if n * 2 + 1 == i.food {
                out.push(sprite(half, x, y));
            }
        }
        y_air -= 10;
    }

    // 氧气泡：原版逻辑，气泡爆掉的声音这次不跟着（替换整排后引擎那套状态不走）。
    let max_air = i.max_air.max(1);
    let air = i.air.clamp(0, max_air);
    if i.under_water || air < max_air {
        let vehicle_rows = ((i.vehicle_hearts as f32) / 10.0).ceil() as i32;
        let y = y_air - (vehicle_rows - 1) * 10;
        let bubble =
            |offset: i32| (((air + offset) as f32 * 10.0) / max_air as f32).ceil() as i32;
        let full = bubble(-2);
        let popping = bubble(0);
        let delay = i32::from(air != 0 && i.under_water);
        let empty = 10 - bubble(delay);
        for b in 1..=10 {
            let x = x_right - (b - 1) * 8 - 9;
            if b <= full {
                out.push(sprite("hud/air", x, y));
            } else if full != popping && b == popping && i.under_water {
                out.push(sprite("hud/air_bursting", x, y));
            } else if b > 10 - empty {
                let wobble = if empty == 10 && i.tick % 2 == 0 {
                    next(2)
                } else {
                    0
                };
                out.push(sprite("hud/air_empty", x, y + wobble));
            }
        }
    }

    out
}