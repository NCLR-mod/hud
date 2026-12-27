//! 药水效果在面板里怎么写：一行一只，增益绿、负面红、中性灰。
//!
//! 效果本身只有服务端读得到（`getActiveEffects` 是服务端的世界查询），所以这里
//! 只做两件事：把注册名译成惯用简写，把 amplifier/ticks 写成"II 1:23"。运输格式
//! 是 `E <注册名> <amplifier> <ticks>`，注册名带命名空间（`minecraft:speed`），
//! 没有空格，所以服务端一行一只直接拼得出来。

/// 一行的三种色调：增益、负面、无所谓。
const BUFF: u32 = 0xFF9B_FF6B;
const DEBUFF: u32 = 0xFFFF_7676;
const PLAIN: u32 = 0xFFE0_E0E0;

/// The label and the tone of one effect id: 0 a buff, 1 a debuff, 2 neither.
/// Unknown (a content mod's own) effects keep their registry name, cut at the
/// namespace.
pub fn label(name: &str) -> (String, u8) {
    let bare = name.rsplit(':').next().unwrap_or(name);
    let (text, tone) = match bare {
        "speed" => ("速度", 0),
        "slowness" => ("缓慢", 1),
        "haste" => ("急迫", 0),
        "mining_fatigue" => ("疲劳", 1),
        "strength" => ("力量", 0),
        "instant_health" => ("瞬疗", 0),
        "instant_damage" => ("瞬伤", 1),
        "jump_boost" => ("跳跃", 0),
        "nausea" => ("反胃", 1),
        "regeneration" => ("再生", 0),
        "resistance" => ("抗性", 0),
        "fire_resistance" => ("抗火", 0),
        "water_breathing" => ("水肺", 0),
        "invisibility" => ("隐身", 0),
        "blindness" => ("失明", 1),
        "night_vision" => ("夜视", 0),
        "hunger" => ("饥饿", 1),
        "weakness" => ("虚弱", 1),
        "poison" => ("中毒", 1),
        "wither" => ("凋零", 1),
        "health_boost" => ("生命上限", 0),
        "absorption" => ("吸收", 0),
        "saturation" => ("饱和", 0),
        "glowing" => ("发光", 2),
        "levitation" => ("飘浮", 2),
        "luck" => ("幸运", 0),
        "unluck" => ("霉运", 1),
        "slow_falling" => ("缓降", 0),
        "conduit_power" => ("潮涌", 0),
        "dolphins_grace" => ("海豚", 0),
        "bad_omen" => ("不祥", 1),
        "raid_omen" => ("袭击", 1),
        "trial_omen" => ("试炼", 2),
        "hero_of_the_village" => ("英雄", 0),
        "darkness" => ("黑暗", 1),
        "oozing" => ("渗液", 1),
        "weaving" => ("织网", 2),
        "wind_charged" => ("蓄风", 2),
        "infested" => ("附身", 1),
        other => (other, 2),
    };
    (text.to_owned(), tone)
}

/// The roman numeral of an effect level, the game's own up to five, then the
/// digits as they are.
pub fn roman(level: i32) -> String {
    match level {
        0 | 1 => String::new(),
        2 => "II".to_owned(),
        3 => "III".to_owned(),
        4 => "IV".to_owned(),
        5 => "V".to_owned(),
        n => n.to_string(),
    }
}

/// The time an effect has left: `1:23`, or an infinity sign for the -1 the
/// game writes for an effect that never runs out.
pub fn clock(ticks: i32) -> String {
    if ticks < 0 {
        return "∞".to_owned();
    }
    let seconds = ticks / 20;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// One panel line for one effect: `速度 II 1:23`, coloured by its tone.
pub fn line(name: &str, amplifier: i32, ticks: i32) -> (String, u32) {
    let (text, tone) = label(name);
    let color = match tone {
        0 => BUFF,
        1 => DEBUFF,
        _ => PLAIN,
    };
    (
        format!("{}{} {}", text, roman(amplifier + 1), clock(ticks)),
        color,
    )
}
