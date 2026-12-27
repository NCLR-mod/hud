//! 作物：读方块状态里的 `age`、脚下耕地 `moisture`、脚下光照，写进准星面板。
//!
//! 只报事实，不猜时间。属性一律从 `block_state_string` 的规范串里解析
//! （`minecraft:wheat[age=3]`、`minecraft:farmland[moisture=7]`），不靠猜属性名和默认值。
//! 光照按原版 `getRawBrightness` = `max(方块光, 天空光 - 天空变暗)`；
//! 小麦/胡萝卜/马铃薯/甜菜根要吃 `>= 9` 才会长，低于 9 直接标出来。
//! 甘蔗不看光照，它按 `age` 0→15 攒够一截，且整柱最多 3 格，所以额外报高度。

use mod_api::{BlockState, LevelRef, LightLayer, ServerHost};

/// 一种作物：方块 id、最高年龄、要不要光照（下界疣、甘蔗不要）。
struct Crop {
    block: &'static str,
    max_age: i32,
    needs_light: bool,
}

const CROPS: &[Crop] = &[
    Crop {
        block: "minecraft:wheat",
        max_age: 7,
        needs_light: true,
    },
    Crop {
        block: "minecraft:carrots",
        max_age: 7,
        needs_light: true,
    },
    Crop {
        block: "minecraft:potatoes",
        max_age: 7,
        needs_light: true,
    },
    Crop {
        block: "minecraft:beetroots",
        max_age: 3,
        needs_light: true,
    },
    Crop {
        block: "minecraft:nether_wart",
        max_age: 3,
        needs_light: false,
    },
];

/// 甘蔗：`age` 0..15 攒一截，最高 3 格。
const CANE: &str = "minecraft:sugar_cane";
const CANE_MAX_AGE: i32 = 15;
const CANE_MAX_HEIGHT: i32 = 3;

/// 是不是作物；是就往 `reply` 里写状态，返回 true。
pub fn lines(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3], reply: &mut String) -> bool {
    let Some(state) = level.block_state(host, pos) else {
        return false;
    };
    let id = state.block().id(host);
    if id == CANE {
        return cane(host, level, pos, reply);
    }
    let Some(crop) = CROPS.iter().find(|crop| crop.block == id) else {
        return false;
    };
    let age = prop(host, state, "age").unwrap_or(0).clamp(0, crop.max_age);

    reply.push_str(&format!("S 成长 {}/{}\n", age, crop.max_age));
    // 进度条用：当前年龄 / 最高年龄。
    reply.push_str(&format!("P {} {}\n", age, crop.max_age));

    let light = raw_light(host, level, pos);
    let soil = if moist(host, level, pos) { "湿润" } else { "干燥" };
    let mut line = format!("S 土壤 {} · 光照 {}", soil, light.max(0));
    if age >= crop.max_age {
        line.push_str(" · 已成熟");
    } else if crop.needs_light && light < 9 {
        line.push_str(" · 光照不足不长");
    }
    reply.push_str(&line);
    reply.push('\n');
    true
}

/// 甘蔗：整柱高度 + 柱顶那一截的 `age`（只有最上面那格在攒年龄）+ 底下的土 + 有没有临水。
fn cane(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3], reply: &mut String) -> bool {
    let same = |host: &mut dyn ServerHost, at: [i32; 3]| {
        level
            .block_state(host, at)
            .map(|state| state.block().id(host) == CANE)
            .unwrap_or(false)
    };
    // 往下找到这一柱的根。
    let mut base = pos;
    while base[1] > pos[1] - 32 && same(host, [base[0], base[1] - 1, base[2]]) {
        base[1] -= 1;
    }
    // 往上找到柱顶。
    let mut top = pos;
    while top[1] < pos[1] + 32 && same(host, [top[0], top[1] + 1, top[2]]) {
        top[1] += 1;
    }
    let height = top[1] - base[1] + 1;
    let age = level
        .block_state(host, top)
        .and_then(|state| prop(host, state, "age"))
        .unwrap_or(0)
        .clamp(0, CANE_MAX_AGE);

    reply.push_str(&format!("S 成长 {}/{} · 高度 {} 格\n", age, CANE_MAX_AGE, height));
    reply.push_str(&format!("P {} {}\n", age, CANE_MAX_AGE));

    let light = raw_light(host, level, [top[0], top[1] + 1, top[2]]);
    let mut line = format!(
        "S 土壤 {} · 临水 {} · 光照 {}",
        ground_name(host, level, base),
        if near_water(host, level, base) { "有" } else { "无" },
        light.max(0)
    );
    if height >= CANE_MAX_HEIGHT {
        line.push_str(" · 已到顶");
    }
    reply.push_str(&line);
    reply.push('\n');
    true
}

/// 甘蔗根下那格方块的短名。
fn ground_name(host: &mut dyn ServerHost, level: LevelRef, base: [i32; 3]) -> &'static str {
    let Some(state) = level.block_state(host, [base[0], base[1] - 1, base[2]]) else {
        return "空";
    };
    match state.block().id(host).as_str() {
        "minecraft:sand" => "沙子",
        "minecraft:red_sand" => "红沙",
        "minecraft:grass_block" => "草方块",
        "minecraft:podzol" => "灰化土",
        "minecraft:coarse_dirt" => "砂土",
        "minecraft:mud" => "泥",
        "minecraft:dirt" => "泥土",
        "minecraft:farmland" => "耕地",
        _ => "其它",
    }
}

/// 甘蔗根那格的四个水平邻格有没有水（原版 `canSurvive` 就是这么找的）。
fn near_water(host: &mut dyn ServerHost, level: LevelRef, base: [i32; 3]) -> bool {
    let y = base[1] - 1;
    [[1, 0], [-1, 0], [0, 1], [0, -1]].iter().any(|d| {
        level
            .block_state(host, [base[0] + d[0], y, base[2] + d[1]])
            .map(|state| {
                let id = state.block().id(host);
                id.contains("water") || id.contains("frosted_ice")
            })
            .unwrap_or(false)
    })
}

/// 从方块状态的规范串里取一个整数属性：`minecraft:wheat[age=3]` → `age` = 3。
fn prop(host: &mut dyn ServerHost, state: BlockState, name: &str) -> Option<i32> {
    let text = host.block_state_string(state)?;
    let open = text.find('[')?;
    let inner = text[open + 1..].trim_end_matches(']');
    for pair in inner.split(',') {
        if let Some((key, value)) = pair.split_once('=') {
            if key.trim() == name {
                return value.trim().parse().ok();
            }
        }
    }
    None
}

/// 原版 `getRawBrightness(pos, 0)`：`max(方块光, 天空光 - 天空变暗)`。
fn raw_light(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3]) -> i32 {
    let block = level.brightness(host, LightLayer::Block, pos).unwrap_or(0);
    let sky = level.brightness(host, LightLayer::Sky, pos).unwrap_or(0);
    let darken = level.get_sky_darken(host).unwrap_or(0);
    block.max(sky - darken)
}

/// 脚下那格耕地是不是湿的（`moisture > 0`）。
fn moist(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3]) -> bool {
    let Some(state) = level.block_state(host, [pos[0], pos[1] - 1, pos[2]]) else {
        return false;
    };
    if state.block().id(host) != "minecraft:farmland" {
        return false;
    }
    prop(host, state, "moisture").unwrap_or(0) > 0
}
