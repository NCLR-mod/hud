//! 战利品光束：地上那一堆掉落物，按品质在它上方立一道光柱。
//!
//! 品质在服务端才读得到（`ItemEntityRef::stack` 是 server side），所以流程是：
//! 客户端每 250ms 问一次"我周围有什么好东西"，服务端扫一遍身边的物品实体，把
//! 坐标和品质打包回一行字符串；客户端在 `submit_custom_geometry` 里画。
//!
//! 光柱是两片十字交叉的竖直四边形，每片切成三段做自下而上的透明衰减，颜色用
//! 原版品质色（黄/青/紫），再贴一小片地面光斑，远处一眼就能看见。
//!
//! 属性（普通）掉落物不发光，只标稀有及以上的。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use mod_api::{
    ClientHost, IPayloadContext, ItemResource, ItemStack, PlayerRef, ServerHost,
    SubmitCustomGeometryEvent, ToClient, ToServer, WorldDepth, WorldQuad,
};

/// 客户端问、服务端答。
pub const ASK_CHANNEL: &str = "hud:beam_ask";
pub const LIST_CHANNEL: &str = "hud:beam_list";

/// 多久问一次（毫秒）。比一帧慢得多，掉落物也不会跑。
const ASK_MS: u64 = 250;
/// 扫描盒子的半径：水平这么远，竖直往上下各放宽一点。
const REACH: f64 = 40.0;
/// 一次最多画多少道光柱，多了就按距离取近的。
const MAX_BEAMS: usize = 18;

/// 一道光柱：世界坐标和品质档位（1 罕见、2 稀有、3 史诗）。
#[derive(Clone, Copy)]
struct Beam {
    x: f64,
    y: f64,
    z: f64,
    kind: u8,
}

static BEAMS: LazyLock<Mutex<Vec<Beam>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static ASK_TOKEN: LazyLock<Mutex<Option<ToServer<String>>>> = LazyLock::new(|| Mutex::new(None));
static LIST_TOKEN: LazyLock<Mutex<Option<ToClient<String>>>> = LazyLock::new(|| Mutex::new(None));
static ASK_QUEUE: LazyLock<Mutex<Vec<(PlayerRef, [f64; 3])>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static LAST_ASK: AtomicU64 = AtomicU64::new(0);
/// 自检计数：问出去的次数、收回来的次数（潜行时显示在左上角）。
static DBG_SENT: AtomicU32 = AtomicU32::new(0);
static DBG_GOT: AtomicU32 = AtomicU32::new(0);

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn install(ask: ToServer<String>, list: ToClient<String>) {
    *lock(&ASK_TOKEN) = Some(ask);
    *lock(&LIST_TOKEN) = Some(list);
}

/// 客户端每 tick 走一下：到了时间就把自己的位置问出去。
pub fn pump(host: &mut dyn ClientHost) {
    let now = host.millis();
    if now.saturating_sub(LAST_ASK.load(Ordering::Relaxed)) < ASK_MS {
        return;
    }
    if !host.playing() {
        lock(&BEAMS).clear();
        return;
    }
    LAST_ASK.store(now, Ordering::Relaxed);
    let Some(player) = host.local_player() else {
        return;
    };
    let Some(at) = player.entity().position(host) else {
        return;
    };
    let token = lock(&ASK_TOKEN).clone();
    if let Some(token) = token {
        let msg = format!("{:.1} {:.1} {:.1}", at[0], at[1], at[2]);
        if token.send(host, &msg).is_ok() {
            DBG_SENT.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 服务端收下问题，放到 tick 末尾处理（世界里读实体得在 tick 上）。
pub fn handle_ask(msg: String, context: &mut dyn IPayloadContext) -> Result<(), String> {
    let player = context
        .player()
        .map_err(|_| "beam: no sending player".to_owned())?;
    let mut parts = msg.split(' ');
    let (Some(x), Some(y), Some(z)) = (parts.next(), parts.next(), parts.next()) else {
        return Ok(());
    };
    let (Ok(x), Ok(y), Ok(z)) = (x.parse::<f64>(), y.parse::<f64>(), z.parse::<f64>()) else {
        return Ok(());
    };
    let mut queue = lock(&ASK_QUEUE);
    queue.retain(|(queued, _)| queued.uuid() != player.uuid());
    queue.push((player, [x, y, z]));
    Ok(())
}

/// 客户端收到一份清单：`x,y,z,档位`，用分号隔开。
pub fn handle_list(text: String, _context: &mut dyn IPayloadContext) -> Result<(), String> {
    let mut beams = Vec::new();
    for entry in text.split(';') {
        let mut fields = entry.split(',');
        let (Some(x), Some(y), Some(z), Some(kind)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(x), Ok(y), Ok(z), Ok(kind)) = (
            x.parse::<f64>(),
            y.parse::<f64>(),
            z.parse::<f64>(),
            kind.parse::<u8>(),
        ) else {
            continue;
        };
        if kind == 0 {
            continue;
        }
        beams.push(Beam { x, y, z, kind });
    }
    DBG_GOT.fetch_add(1, Ordering::Relaxed);
    *lock(&BEAMS) = beams;
    Ok(())
}

/// 服务端 tick 末尾：替每个问过的玩家扫一遍身边的掉落物。
pub fn run(host: &mut dyn ServerHost) {
    let queued = std::mem::take(&mut *lock(&ASK_QUEUE));
    if queued.is_empty() {
        return;
    }
    let token = lock(&LIST_TOKEN).clone();
    let Some(token) = token else {
        return;
    };
    for (player, at) in queued {
        let Some(level) = player.level(host) else {
            continue;
        };
        let min = [at[0] - REACH, at[1] - 24.0, at[2] - REACH];
        let max = [at[0] + REACH, at[1] + 32.0, at[2] + REACH];
        let mut list = String::new();
        if let Some(entities) = level.entities_in(host, min, max) {
            for entity in entities {
                let Some(item) = host.item_entity(entity) else {
                    continue;
                };
                let Some(stack) = item.stack(host) else {
                    continue;
                };
                let kind = tier_of(host, &stack);
                if kind == 0 {
                    continue;
                }
                let Some(pos) = entity.position(host) else {
                    continue;
                };
                if !list.is_empty() {
                    list.push(';');
                }
                list.push_str(&format!(
                    "{:.2},{:.2},{:.2},{}",
                    pos[0], pos[1], pos[2], kind
                ));
            }
        }
        let _ = token.send(host, player, &list);
    }
}

/// 满地都是、掉一地也不心疼的方块：不给光。
fn junk(short: &str) -> bool {
    short.ends_with("_leaves")
        || matches!(
            short,
            "dirt"
                | "coarse_dirt"
                | "rooted_dirt"
                | "grass_block"
                | "podzol"
                | "mycelium"
                | "stone"
                | "cobblestone"
                | "mossy_cobblestone"
                | "deepslate"
                | "cobbled_deepslate"
                | "netherrack"
                | "end_stone"
                | "sand"
                | "red_sand"
                | "gravel"
                | "clay"
                | "clay_ball"
                | "snow_block"
                | "snow"
                | "snowball"
                | "ice"
                | "packed_ice"
                | "blue_ice"
                | "tuff"
                | "calcite"
                | "andesite"
                | "diorite"
                | "granite"
                | "basalt"
                | "blackstone"
                | "soul_sand"
                | "soul_soil"
                | "magma_block"
        )
}

/// 分档规则（六档配色）：白(木石) - 绿(铁铜) - 蓝(钻石/金) - 紫(下界合金) - 金(特殊武器) - 橙(传说)。
/// 工具和盔甲一律按原材料定档，前缀是什么料就是什么色；附魔只往上抬一级；
/// 三叉戟、重锤这类特殊武器固定金色，附魔也不变色。
fn tier_of(host: &mut dyn ServerHost, stack: &ItemStack) -> u8 {
    let id = stack.item().id(host);
    let short = id.strip_prefix("minecraft:").unwrap_or(&id);
    if junk(short) {
        return 0;
    }
    let base = base_tier(short);
    if base == 5 {
        return 5;
    }
    if ItemResource::of(stack).foil(host) {
        return (base + 1).min(6);
    }
    base
}

/// 不看附魔的底档。
fn base_tier(short: &str) -> u8 {
    // 六档·橙：传说
    if matches!(
        short,
        "nether_star" | "dragon_egg" | "elytra" | "enchanted_golden_apple" | "totem_of_undying"
    ) {
        return 6;
    }
    // 五档·金：特殊武器，固定金色
    if matches!(short, "trident" | "mace") {
        return 5;
    }
    // 四档·紫：下界合金与地牢级宝物
    if short.starts_with("netherite_")
        || matches!(
            short,
            "ancient_debris"
                | "beacon"
                | "conduit"
                | "heart_of_the_sea"
                | "heavy_core"
                | "netherite_upgrade_smithing_template"
                | "shulker_shell"
        )
    {
        return 4;
    }
    // 三档·蓝：钻石系、金系、绿宝石系
    if short.starts_with("diamond_")
        || short.starts_with("golden_")
        || matches!(
            short,
            "diamond"
                | "diamond_block"
                | "emerald"
                | "emerald_block"
                | "gold_ingot"
                | "gold_block"
                | "gold_nugget"
                | "raw_gold"
                | "enchanted_book"
                | "golden_apple"
                | "golden_carrot"
                | "glistering_melon_slice"
        )
    {
        return 3;
    }
    // 二档·绿：铁系、锁链系、铜系，以及常见的值钱散料
    if short.starts_with("iron_")
        || short.starts_with("chainmail_")
        || short.starts_with("copper_")
        || matches!(
            short,
            "iron_ingot"
                | "iron_block"
                | "iron_nugget"
                | "raw_iron"
                | "copper_ingot"
                | "raw_copper"
                | "copper_block"
                | "coal"
                | "charcoal"
                | "redstone"
                | "lapis_lazuli"
                | "lapis_block"
                | "amethyst_shard"
                | "quartz"
                | "ender_pearl"
                | "ender_eye"
                | "blaze_rod"
                | "ghast_tear"
                | "nautilus_shell"
                | "echo_shard"
                | "glowstone_dust"
                | "slime_ball"
                | "experience_bottle"
                | "honey_bottle"
                | "gunpowder"
                | "string"
                | "leather"
                | "feather"
                | "bone"
                | "flint"
                | "wheat"
                | "bread"
                | "carrot"
                | "potato"
                | "baked_potato"
                | "apple"
                | "book"
                | "paper"
                | "sugar_cane"
                | "bamboo"
                | "honeycomb"
                | "cooked_beef"
                | "cooked_porkchop"
                | "cooked_chicken"
                | "cooked_mutton"
                | "cooked_salmon"
                | "cooked_cod"
        )
    {
        return 2;
    }
    // 原木、矿石、块类按常用料算绿
    if short.ends_with("_log")
        || short.ends_with("_wood")
        || short.ends_with("_stem")
        || short.ends_with("_ore")
        || short.ends_with("_block")
        || short.ends_with("_nugget")
        || short.ends_with("_ingot")
    {
        return 2;
    }
    // 一档·白：木、石、皮革做的东西，以及其余杂物
    1
}
/// 潜行时左上角的一行自检：收到几道光、本地存了几道、问过服务端几次。
pub fn debug_line() -> Option<String> {
    let got = DBG_GOT.load(Ordering::Relaxed);
    if got == 0 && DBG_SENT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let beams = lock(&BEAMS).len();
    Some(format!(
        "光束 问{} 收{} 亮{}",
        DBG_SENT.load(Ordering::Relaxed),
        got,
        beams
    ))
}

/// 每帧世界几何里画光柱。深度测试开着：隔着石头看不见，走到跟前才露出来。
pub fn draw(_host: &dyn ClientHost, event: &mut SubmitCustomGeometryEvent<'_>) {
    let beams = lock(&BEAMS);
    if beams.is_empty() {
        return;
    }
    let camera = event.view.camera;
    let t = event.view.game_time as f32;
    // 近的先画，远处太多就砍掉。
    let mut picked: Vec<(f64, Beam)> = beams
        .iter()
        .map(|beam| {
            let dx = beam.x - camera[0];
            let dz = beam.z - camera[2];
            (dx * dx + dz * dz, *beam)
        })
        .filter(|(_, beam)| beam.x.is_finite() && beam.z.is_finite())
        .collect();
    picked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut quads: Vec<WorldQuad> = Vec::with_capacity(MAX_BEAMS * 96);
    for (_, beam) in picked.into_iter().take(MAX_BEAMS) {
        push_beam(&mut quads, &beam, t);
    }
    drop(beams);
    if !quads.is_empty() {
        // 容量不够时引擎整批拒绝，什么都不画，不会画一半。
        let _ = event.draw.quads(&quads);
    }
}



/// 把颜色往白里推：光柱中心那一条要接近白色，才像发光而不是染色玻璃。
fn toward_white(rgb: u32, amount: f32) -> u32 {
    let mix = |channel: u32| -> u32 {
        let value = channel as f32;
        (value + (255.0 - value) * amount).clamp(0.0, 255.0).round() as u32
    };
    (mix((rgb >> 16) & 0xFF) << 16) | (mix((rgb >> 8) & 0xFF) << 8) | mix(rgb & 0xFF)
}

fn push_beam(quads: &mut Vec<WorldQuad>, beam: &Beam, t: f32) {
    // 六档：白、绿、蓝、紫、金、橙；越高越亮、顶端张得越开。
    let (height, rgb, top_half, strength) = match beam.kind {
        1 => (3.5f64, 0xF2_F2F2u32, 0.16f64, 0.55f32),
        2 => (5.0, 0x6B_E06B, 0.20, 0.68),
        3 => (6.5, 0x5A_A0FF, 0.23, 0.76),
        4 => (9.0, 0xB0_5CFF, 0.26, 0.82),
        5 => (12.0, 0xFF_C63A, 0.30, 0.86),
        _ => (15.0, 0xFF_7A20, 0.34, 0.90),
    };
    // 参考图里的光束是"底下一根细线、往上张开成漏斗"：根部极细，顶端张到最大。
    let base_half = 0.025f64;
    let core_rgb = toward_white(rgb, 0.68);
    let phase = ((beam.x * 12.9898 + beam.z * 78.233) as f32).sin() * 6.283;
    let pulse = 0.87 + 0.13 * (t * 0.06 + phase).sin();
    let (x, z) = (beam.x, beam.z);
    let y0 = beam.y + 0.04;

    // 三片薄片互成 60°，绕一圈；每片横向五等分，中间那条偏白偏实，两侧羽化。
    const PLANES: [(f64, f64); 3] = [(1.0, 0.0), (0.5, 0.866), (-0.5, 0.866)];
    const EDGES: [f64; 6] = [-1.0, -0.55, -0.16, 0.16, 0.55, 1.0];
    const STRIP: [f32; 5] = [0.10, 0.34, 1.0, 0.34, 0.10];
    // 竖直方向：根部淡入、下半段最亮、往上逐渐散掉。
    const RISE: [f64; 6] = [0.0, 0.10, 0.30, 0.55, 0.80, 1.0];
    const BAND: [f32; 5] = [0.45, 1.0, 0.95, 0.62, 0.22];

    for (dx, dz) in PLANES {
        for band in 0..5usize {
            let low_f = RISE[band];
            let high_f = RISE[band + 1];
            let low = y0 + height * low_f;
            let high = y0 + height * high_f;
            // 漏斗：每段宽度按它在光柱上的高度插值。
            let low_half = base_half + (top_half - base_half) * low_f;
            let high_half = base_half + (top_half - base_half) * high_f;
            for strip in 0..5usize {
                let a0 = EDGES[strip];
                let a1 = EDGES[strip + 1];
                let alpha =
                    (255.0 * strength * BAND[band] * STRIP[strip] * pulse).clamp(0.0, 255.0) as u32;
                if alpha < 2 {
                    continue;
                }
                // 整道光柱统一用中间那条抬白后的颜色，外围只是变淡，不再分色。
                let color = core_rgb;
                quads.push(WorldQuad::new(
                    [
                        [x + dx * a0 * low_half, low, z + dz * a0 * low_half],
                        [x + dx * a1 * low_half, low, z + dz * a1 * low_half],
                        [x + dx * a1 * high_half, high, z + dz * a1 * high_half],
                        [x + dx * a0 * high_half, high, z + dz * a0 * high_half],
                    ],
                    (alpha << 24) | color,
                    WorldDepth::Tested,
                ));
            }
        }
    }

    // 地面上的一小圈亮光。物品本体上不再叠竖片：那两片是贴在物品上的薄片，
    // 从侧面看就是一张纸，删掉。
    for (radius, weight) in [(0.62f64, 0.16f32), (0.40, 0.26), (0.20, 0.42)] {
        let alpha = (255.0 * strength * weight * pulse).clamp(0.0, 255.0) as u32;
        quads.push(WorldQuad::new(
            [
                [x - radius, y0 - 0.02, z - radius],
                [x + radius, y0 - 0.02, z - radius],
                [x + radius, y0 - 0.02, z + radius],
                [x - radius, y0 - 0.02, z + radius],
            ],
            (alpha << 24) | rgb,
            WorldDepth::Tested,
        ));
    }
}