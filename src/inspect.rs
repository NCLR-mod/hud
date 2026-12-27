//! 参考 Jade 的 vanilla 插件：方块状态里就能读到的补充信息。
//!
//! Jade 给红石线、中继器、比较器、拉杆/按钮、红石灯、活塞、音符盒、蜂箱、
//! 堆肥桶、炼药锅、营火、蜡烛、重生锚、漏斗、日光探测器各挂了一个 provider，
//! 信息全在方块状态里。本模块在客户端就能读，所以直接读、不占通道：
//! 属性一律从 `block_state_string` 的规范串里解析（`minecraft:repeater[delay=3]`），
//! 不猜属性名和默认值，和 `crop.rs` 一个路子。
//!
//! 另外两项是 Jade 调试插件里默认关掉的：`方块状态`（整条规范串）和
//! `注册名称`（注册 id）。这里同样默认关，面板不至于天天挂一串英文。

use mod_api::{BlockState, Host};

/// 面板里的补充信息行，按显示顺序排好。
///
/// `details` 是「方块详细信息」设置，`states`/`registry` 是调试那两项。
pub fn lines(
    host: &dyn Host,
    state: BlockState,
    details: bool,
    states: bool,
    registry: bool,
) -> Vec<String> {
    let Some(text) = host.block_state_string(state) else {
        return Vec::new();
    };
    let name = text
        .split('[')
        .next()
        .unwrap_or(text.as_str())
        .trim()
        .to_owned();
    let mut out = Vec::new();
    // Jade 的注册名称 / 方块状态都在最上面一行，紧跟着名字。
    if registry {
        out.push(format!("注册名称: {name}"));
    }
    if states {
        out.push(format!("方块状态: {text}"));
    }
    if !details {
        return out;
    }
    let props = properties(&text);
    let get = |key: &str| props.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str());
    let on_off = |value: Option<&str>| match value {
        Some("true") => "开",
        Some("false") => "关",
        _ => "未知",
    };
    match name.as_str() {
        "minecraft:redstone_wire" => {
            if let Some(power) = get("power") {
                out.push(format!("红石强度: {power}"));
            }
        }
        "minecraft:repeater" => {
            if let Some(delay) = get("delay") {
                out.push(format!("延迟: {delay} 刻"));
            }
            out.push(format!("状态: {}", on_off(get("powered"))));
            if get("locked") == Some("true") {
                out.push("已锁定".to_owned());
            }
        }
        "minecraft:comparator" => {
            let mode = match get("mode") {
                Some("subtract") => "减法器",
                _ => "比较器",
            };
            out.push(format!("模式: {mode}"));
            out.push(format!("状态: {}", on_off(get("powered"))));
        }
        "minecraft:lever" => out.push(format!("状态: {}", on_off(get("powered")))),
        "minecraft:hopper" => match get("enabled") {
            Some("false") => out.push("状态: 被锁定".to_owned()),
            _ => out.push("状态: 启用".to_owned()),
        },
        "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" | "minecraft:redstone_lamp" => {
            out.push(format!("状态: {}", on_off(get("lit"))))
        }
        "minecraft:piston" | "minecraft:sticky_piston" | "minecraft:observer" => {
            out.push(format!("状态: {}", on_off(get("extended"))))
        }
        "minecraft:note_block" => {
            if let Some(note) = get("note") {
                out.push(format!("音高: {note} / 24"));
            }
            if let Some(instrument) = get("instrument") {
                out.push(format!("乐器: {}", instrument_name(instrument)));
            }
        }
        "minecraft:beehive" | "minecraft:bee_nest" => {
            if let Some(honey) = get("honey_level") {
                out.push(format!("蜂蜜: {honey} / 5"));
            }
        }
        "minecraft:composter" => {
            if let Some(level) = get("level") {
                out.push(format!("堆肥: {level} / 8"));
            }
        }
        "minecraft:water_cauldron" | "minecraft:lava_cauldron" | "minecraft:powder_snow_cauldron" => {
            if let Some(level) = get("level") {
                out.push(format!("液面: {level} / 3"));
            }
        }
        "minecraft:campfire" | "minecraft:soul_campfire" => {
            out.push(format!("状态: {}", on_off(get("lit"))))
        }
        "minecraft:respawn_anchor" => {
            if let Some(charges) = get("charges") {
                out.push(format!("充能: {charges} / 4"));
            }
        }
        "minecraft:daylight_detector" => {
            let mode = match get("inverted") {
                Some("true") => "测夜",
                _ => "测昼",
            };
            out.push(format!("模式: {mode}"));
        }
        "minecraft:jukebox" => {
            let record = match get("has_record") {
                Some("true") => "有",
                _ => "无",
            };
            out.push(format!("唱片: {record}"));
        }
        other => {
            // 按钮、压力板、铜灯泡、蜡烛这几族只按后缀认，名字太多不一一列。
            if other.ends_with("_button") || other.ends_with("_pressure_plate") {
                out.push(format!("状态: {}", on_off(get("powered"))));
            } else if other.ends_with("_bulb") {
                out.push(format!("状态: {}", on_off(get("lit"))));
            } else if other.ends_with("_candle") {
                if let Some(count) = get("candles") {
                    out.push(format!("蜡烛: {count} 根"));
                }
                out.push(format!("状态: {}", on_off(get("lit"))));
            }
        }
    }
    out
}

/// 规范串里的属性表：`minecraft:oak_log[axis=y,waterlogged=false]` → 两组。
fn properties(text: &str) -> Vec<(String, String)> {
    let Some(open) = text.find('[') else {
        return Vec::new();
    };
    let inner = text[open + 1..].trim_end_matches(']');
    let mut out = Vec::new();
    for pair in inner.split(',') {
        if let Some((key, value)) = pair.split_once('=') {
            out.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    out
}

/// 音符盒的乐器。原版用的就是这些 id，中文名按原版译名；认不出的原样显示。
fn instrument_name(id: &str) -> String {
    match id {
        "harp" => "钢琴",
        "basedrum" => "底鼓",
        "snare" => "小鼓",
        "hat" => "击鼓沿",
        "guitar" => "贝斯",
        "flute" => "长笛",
        "bell" => "铃铛",
        "chime" => "风铃",
        "xylophone" => "木琴",
        "iron_xylophone" => "铁木琴",
        "cow_bell" => "牛铃",
        "didgeridoo" => "迪吉里杜管",
        "bit" => "芯片",
        "banjo" => "班卓琴",
        "pling" => "电子琴",
        "zombie" => "僵尸",
        "skeleton" => "骷髅",
        "creeper" => "苦力怕",
        "dragon" => "末影龙",
        "wither_skeleton" => "凋灵骷髅",
        "piglin" => "猪灵",
        "custom_head" => "自定义头颅",
        other => return other.to_owned(),
    }
    .to_owned()
}
