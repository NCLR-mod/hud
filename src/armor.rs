//! 身上穿的护甲：每一件的**材质**、**它自己给多少护甲值**、以及**有没有附魔**。
//!
//! 血条上面那排小盾牌不再一律用原版的白色 —— 每一颗按"给它点数的那一件"的材质上色：
//! 头盔的点数先占满前几颗、再是胸甲、护腿、靴子，所以钻石头 + 铁胸就是"前一颗半青、
//! 后面白"。
//!
//! 0.5.2 起颜色按参考图调艳：先按原样把图标画一遍（保住原版的明暗和金属高光），再用
//! 同一张图乘一层高饱和的材质色贴上去，得到的色相比"纯乘法"亮得多。附魔的部件不再写
//! `+N`，而是这一颗图标自己发紫光：先垫一圈放大一像素的紫色轮廓，再在图标上罩一层淡紫。
//!
//! 材质看物品 id 的材质段（`diamond_chestplate` → `diamond`），护甲值是原版数值表。
//! 0.5.4 起不看附魔：这一排只回答"穿了什么、一共多少点"，不发任何光效。

use mod_api::{ClientHost, EquipmentSlot, ItemStack};

/// 四件护甲，从头到脚，附带它在材质表里的列号。
const SLOTS: [(EquipmentSlot, usize); 4] = [
    (EquipmentSlot::Head, 0),
    (EquipmentSlot::Chest, 1),
    (EquipmentSlot::Legs, 2),
    (EquipmentSlot::Feet, 3),
];

/// 材质的颜色，按高饱和挑（铺在图标上时还会和原版的明暗混合一次）。
const LEATHER: u32 = 0xFFFF8A1A;
const CHAIN: u32 = 0xFFC8F0FF;
const IRON: u32 = 0xFFFFFFFF;
const GOLD: u32 = 0xFFFFE600;
const DIAMOND: u32 = 0xFF18FFFF;
const NETHERITE: u32 = 0xFFC77DFF;
const TURTLE: u32 = 0xFF5CFF7A;
const PLAIN: u32 = 0xFFB0_B0B0;
const ELYTRA: u32 = 0xFFFF66FF;

/// 一件护甲读出来的两件事。
pub struct Piece {
    /// 材质色。
    pub colour: u32,
    /// 这一件自己的护甲值（原版数值）。
    pub points: u8,
    /// 是否为鞘翅（0 护甲值也要显示）。
    pub elytra: bool,
}

/// 这一帧身上穿的四件，从头到脚；没穿的那件不出现。
pub fn pieces(host: &mut dyn ClientHost) -> Vec<Piece> {
    let mut out = Vec::with_capacity(4);
    let Some(player) = host.local_player() else {
        return out;
    };
    let Some(living) = host.living(player.entity()) else {
        return out;
    };
    for (slot, column) in SLOTS {
        let Some(stack) = living.equipment(host, slot) else {
            continue;
        };
        out.push(read(host, &stack, column));
    }
    // 0.6.9：远程服务器上客户端可能拿不到实体装备槽，回退从本地玩家背包识别护甲。
    if out.is_empty() {
        if let Some(items) = player.inventory(host) {
            let mut found: [Option<Piece>; 4] = [None, None, None, None];
            for stack in &items {
                let id = stack.item().id(host);
                let path = id.strip_prefix("minecraft:").unwrap_or(&id).to_owned();
                let is_armor = path.ends_with("_helmet") || path.ends_with("_chestplate")
                    || path.ends_with("_leggings") || path.ends_with("_boots") || path == "turtle_helmet"
                    || path == "elytra" || path.ends_with("_elytra");
                if !is_armor { continue; }
                let (_, column) = split(&path, 0);
                if found[column].is_none() {
                    found[column] = Some(read(host, stack, column));
                }
            }
            for piece in found.into_iter().flatten() {
                out.push(piece);
            }
        }
    }
    out
}

/// 这件护甲在材质表里的颜色给它多少点护甲值。
fn read(host: &dyn ClientHost, stack: &ItemStack, column: usize) -> Piece {
    let id = stack.item().id(host);
    let path = id.strip_prefix("minecraft:").unwrap_or(&id);
    let (material, slot) = split(path, column);
    // 0.6.6：兼容带命名空间/模组前缀的护甲 id，按关键字识别材质等级颜色。
    let material = if material.is_empty() {
        ["netherite", "diamond", "chainmail", "golden", "turtle", "leather", "iron"]
            .into_iter()
            .find(|m| path.contains(m))
            .unwrap_or("")
    } else {
        material
    };
    let is_elytra = path == "elytra" || path.ends_with("_elytra");
    let (colour, points) = if is_elytra { (ELYTRA, 0) } else { armour(material, slot) };
    Piece { colour, points, elytra: is_elytra }
}

/// 把物品 id 拆成材质与部位：`diamond_chestplate` → (`diamond`, 1)。
fn split(path: &str, column: usize) -> (&str, usize) {
    for (suffix, slot) in [
        ("_helmet", 0usize),
        ("_chestplate", 1),
        ("_leggings", 2),
        ("_boots", 3),
    ] {
        if let Some(material) = path.strip_suffix(suffix) {
            return (material, slot);
        }
    }
    // 海龟壳、鞘翅这类不成套的：部位按它自己的名字算，材质就是它。
    match path {
        "turtle_helmet" => ("turtle", 0),
        "elytra" => ("elytra", 1),
        _ => ("", column),
    }
}

/// 原版的护甲数值表：材质 × 部位 → (材质色, 护甲值)。
fn armour(material: &str, slot: usize) -> (u32, u8) {
    // 顺序同 `split`：头盔、胸甲、护腿、靴子。
    let (colour, table): (u32, [u8; 4]) = match material {
        "leather" => (LEATHER, [1, 3, 2, 1]),
        "chainmail" => (CHAIN, [2, 5, 4, 1]),
        "iron" => (IRON, [2, 6, 5, 2]),
        "golden" => (GOLD, [2, 5, 3, 1]),
        "diamond" => (DIAMOND, [3, 8, 6, 3]),
        "netherite" => (NETHERITE, [3, 8, 6, 3]),
        "turtle" => (TURTLE, [2, 0, 0, 0]),
        // 鞘翅不给护甲值，别的 mod 的护甲也归到这里：灰、零，但看得见穿了。
        _ => (PLAIN, [0, 0, 0, 0]),
    };
    (colour, table[slot.min(3)])
}
