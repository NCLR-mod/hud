//! 死亡点探针（0.3.4）：把"Return to where you died?"这条消息背后的按钮命令
//! 和死亡瞬间自己的坐标一起打回聊天栏。
//!
//! 为什么需要它：服务器那个"回死亡点"插件只在聊天里推一个按钮，坐标存在服务端。
//! 客户端拿到的组件其实是完整的 —— `client_chat_received` 交给我们的是 `&mut Text`，
//! 里面有 `style.click`（`TextClick::RunCommand(String)`）和 `style.hover`
//! （`TextHover::Text`）。所以按钮背后到底是 `/tp @s 86 90 22` 还是 `/back`，
//! 客户端是读得到的，只是原版从来不显示给它看。
//!
//! 输出一行：
//!   `[hud] 死亡点 86 90 22 · 按钮=/tp 86.5 90.0 22.5 · 悬浮=点击传送`
//! 读不到按钮命令时写 `按钮=无` —— 那就说明插件只发了 `/back` 这类不带坐标的命令，
//! 坐标只能靠死亡瞬间自己记的这份。
//!
//! 时机：聊天钩子没有 host 可以调，所以只把结果存起来，等同一个 tick 的
//! `client_tick_post` 再读坐标、发聊天。死亡到复活之间玩家实体还在原地，
//! 这时候读到的就是死亡位置（Y 是脚底，跟传送落点差半格到一格）。

use std::sync::Mutex;

use mod_api::text::{TextClick, TextContent, TextHover};
use mod_api::{ClientHost, Text};

/// 触发词：插件给死者单独推的那一行。原版死亡消息里没有这句。
const TRIGGER: &str = "Return to where you died";
/// 组件树最多走这么深（原版上限 100，这里只是防坏数据）。
const MAX_DEPTH: usize = 12;

#[derive(Default)]
struct Pending {
    /// 拍平后的整行文字，只用来看命中没命中。
    #[allow(dead_code)]
    line: String,
    cmd: Option<String>,
    hover: Option<String>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 把一棵组件树拍成纯文本，顺手抓第一个按钮命令和第一个悬浮文字。
fn walk(t: &Text, depth: usize, out: &mut String, cmd: &mut Option<String>, hover: &mut Option<String>) {
    if depth > MAX_DEPTH {
        return;
    }
    match &t.content {
        TextContent::Literal(s) => out.push_str(s),
        TextContent::Translatable { key, fallback, arguments } => {
            out.push_str(fallback.as_deref().unwrap_or(key.as_str()));
            for a in arguments {
                walk(a, depth + 1, out, cmd, hover);
            }
        }
        _ => {}
    }
    if cmd.is_none() {
        *cmd = match &t.style.click {
            Some(TextClick::RunCommand(c)) => Some(c.clone()),
            Some(TextClick::SuggestCommand(c)) => Some(format!("(填入) {c}")),
            Some(TextClick::OpenUrl(u)) => Some(format!("(链接) {u}")),
            Some(TextClick::Custom { id, .. }) => Some(format!("(自定义) {id}")),
            _ => None,
        };
    }
    if hover.is_none() {
        if let Some(TextHover::Text(h)) = &t.style.hover {
            let mut s = String::new();
            let mut junk_cmd = None;
            let mut junk_hover = None;
            walk(h, depth + 1, &mut s, &mut junk_cmd, &mut junk_hover);
            if !s.is_empty() {
                *hover = Some(s);
            }
        }
    }
    for c in &t.children {
        walk(c, depth + 1, out, cmd, hover);
    }
}

/// 聊天钩子里调：只记，不发（这里没有 host）。
pub fn on_chat(message: &Text) {
    let mut plain = String::new();
    let mut cmd = None;
    let mut hover = None;
    walk(message, 0, &mut plain, &mut cmd, &mut hover);
    if !plain.contains(TRIGGER) {
        return;
    }
    *lock(&PENDING) = Some(Pending { line: plain, cmd, hover });
}

/// 客户端 tick 末尾调：有存货就补上坐标，打进聊天栏。
pub fn pump(host: &mut dyn ClientHost) {
    let Some(p) = lock(&PENDING).take() else {
        return;
    };
    if !host.setting_bool("deathpoint").unwrap_or(true) {
        return;
    }
    let at = host
        .local_player()
        .and_then(|player| player.entity().position(&*host));
    let mut s = String::from("[hud] ");
    match at {
        Some(a) => s.push_str(&format!(
            "死亡点 {} {} {}",
            a[0].floor() as i32,
            a[1].floor() as i32,
            a[2].floor() as i32
        )),
        None => s.push_str("死亡点 坐标读不到（已经复活了）"),
    }
    match p.cmd {
        Some(c) => s.push_str(&format!(" · 按钮={c}")),
        None => s.push_str(" · 按钮=无（插件没下发命令）"),
    }
    if let Some(h) = p.hover {
        s.push_str(&format!(" · 悬浮={h}"));
    }
    let _ = host.chat_line(Text::literal(s));
}
