//! Damage numbers over the mobs in reach: each hit's amount floats up from the
//! head it landed on and fades.
//!
//! The numbers come from the server, because a client's copy of a mob keeps no
//! health: the client asks every few ticks, the server reads the mobs within
//! [`RANGE`] of that player and answers `id health` a line each. A fall in that
//! health between two answers is a hit, hung over the mob it landed on.
//!
//! There are no bars here any more: the numbers alone say how hard a hit was
//! without putting anything else over the view.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use mod_api::{
    ClientHost, EntityRef, GuiRenderPostEvent, IPayloadContext, PlayerRef, ServerHost, ToClient,
    ToServer,
};

/// The client's question and the server's answer.
pub const ASK_CHANNEL: &str = "hud:mobs_ask";
pub const STAT_CHANNEL: &str = "hud:mobs_stat";

/// How often the client asks, in milliseconds; the server's own reach in
/// blocks; and how many mobs one answer carries.
const ASK_MS: u64 = 150;
const RANGE: f64 = 24.0;
const MAX_MOBS: usize = 12;

/// How far a damage number still shows: past this the mob is a speck and a
/// number over it would only clutter the view.
const NUMBER_REACH: f64 = 16.0;

/// How long a damage number lives, and how far it rises while it does.
const NUMBER_MS: u64 = 850;
const NUMBER_RISE: f32 = 12.0;

/// The colour of a damage number.
const HURT: (u32, u32, u32) = (0xFF, 0x6A, 0x4A);

/// One mob the server last reported: its handle and its health then.
struct Watch {
    entity: EntityRef,
    health: f32,
}

/// One hit worth a number: where it landed, how much, and when.
struct Hurt {
    at: [f64; 3],
    amount: f32,
    born: u64,
}

static ASK_TOKEN: LazyLock<Mutex<Option<ToServer<String>>>> = LazyLock::new(|| Mutex::new(None));
static STAT_TOKEN: LazyLock<Mutex<Option<ToClient<String>>>> = LazyLock::new(|| Mutex::new(None));
/// The players waiting for an answer, taken at the end of the server tick.
static QUEUE: LazyLock<Mutex<Vec<PlayerRef>>> = LazyLock::new(|| Mutex::new(Vec::new()));
/// The last answer, as the server wrote it: `id health` a line each.
static STATS: LazyLock<Mutex<Vec<(u32, f32)>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static WATCHED: LazyLock<Mutex<Vec<Watch>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static HURTS: LazyLock<Mutex<Vec<Hurt>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static LAST_ASK: AtomicU64 = AtomicU64::new(0);

/// Lock a static table, reading through a poisoned lock rather than failing
/// every later call on it.
fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Install the two payload ends, once, at registration.
pub fn install(ask: ToServer<String>, stat: ToClient<String>) {
    *lock(&ASK_TOKEN) = Some(ask);
    *lock(&STAT_TOKEN) = Some(stat);
}

/// The point a damage number rises from: the mob's eyes, the one point on the
/// model certainly on its head. A mob the client cannot read an eye height for
/// falls back to the top middle of its box.
fn hit_point(entity: &EntityRef, host: &dyn ClientHost) -> Option<[f64; 3]> {
    if let Some(eyes) = entity.eye_position(host) {
        return Some(eyes);
    }
    let bounds = entity.bounding_box(host)?;
    Some([
        (bounds[0][0] + bounds[1][0]) * 0.5,
        bounds[1][1],
        (bounds[0][2] + bounds[1][2]) * 0.5,
    ])
}

/// The client's receiving side: the newest answer, one mob a line.
pub fn handle_stat(text: String, _context: &mut dyn IPayloadContext) -> Result<(), String> {
    let mut table = Vec::new();
    for line in text.lines() {
        // `id health`: anything past the second field is ignored.
        let mut parts = line.split(' ');
        let (Some(id), Some(health)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(id), Ok(health)) = (id.parse::<u32>(), health.parse::<f32>()) else {
            continue;
        };
        table.push((id, health));
    }
    *lock(&STATS) = table;
    Ok(())
}

/// The server's receiving side: queue the player asking, answered on the
/// server tick where the world is safe to read.
pub fn handle_ask(_ask: String, context: &mut dyn IPayloadContext) -> Result<(), String> {
    // 0.6.11：玩家上下文暂不可用时跳过这一问，不能返回 Err 让引擎断开连接。
    let Ok(player) = context.player() else {
        return Ok(());
    };
    let mut queue = lock(&QUEUE);
    if let Some(existing) = queue
        .iter_mut()
        .find(|queued| queued.uuid() == player.uuid())
    {
        // 死亡/换维度后实体 id 会变，刷新成最新的发送者。
        *existing = player;
    } else {
        queue.push(player);
    }
    Ok(())
}

/// Once a client tick: ask the server again when the last answer is old
/// enough, hold the mobs it named by handle, and turn every fall in health
/// into a number. A mob the client cannot resolve any more is dropped.
pub fn pump(host: &mut dyn ClientHost) {
    let now = host.millis();
    let Some(player) = host.local_player() else {
        lock(&WATCHED).clear();
        return;
    };
    // 0.6.11：确认本机玩家已进入世界后再问服务端，菜单/加载阶段不再发请求。
    if now.saturating_sub(LAST_ASK.load(Ordering::Relaxed)) >= ASK_MS {
        if let Some(token) = lock(&ASK_TOKEN).clone() {
            if token.send(host, &String::new()).is_ok() {
                LAST_ASK.store(now, Ordering::Relaxed);
            }
        }
    }
    let me = player.entity();
    let previous = lock(&WATCHED);
    let table = lock(&STATS);
    let mut fresh: Vec<Watch> = Vec::new();
    let mut hurts: Vec<Hurt> = Vec::new();
    for (id, health) in table.iter() {
        let Some(entity) = host.entity(*id) else {
            continue;
        };
        if entity.id() == me.id() {
            continue;
        }
        if let Some(before) = previous.iter().find(|watch| watch.entity.id() == *id) {
            let lost = before.health - *health;
            if lost > 0.05 {
                if let Some(at) = hit_point(&entity, host) {
                    hurts.push(Hurt {
                        at,
                        amount: lost,
                        born: now,
                    });
                }
            }
        }
        fresh.push(Watch {
            entity,
            health: *health,
        });
    }
    drop(table);
    drop(previous);
    *lock(&WATCHED) = fresh;
    if !hurts.is_empty() {
        let mut numbers = lock(&HURTS);
        numbers.extend(hurts);
        let excess = numbers.len().saturating_sub(32);
        numbers.drain(..excess);
    }
}

/// The end of a server tick: answer every player who asked, with the mobs in
/// reach of their eyes. The queue is taken out of the lock, not worked on
/// inside it - the sends below run the game's network path, which must never
/// meet a lock this hook still held.
pub fn run(host: &mut dyn ServerHost) {
    let queued = std::mem::take(&mut *lock(&QUEUE));
    if queued.is_empty() {
        return;
    }
    let mut replies: Vec<(PlayerRef, String)> = Vec::new();
    for player in queued {
        replies.push((player, answer(host, player)));
    }
    let token = lock(&STAT_TOKEN).clone();
    let Some(token) = token else { return };
    for (player, reply) in replies {
        let _ = token.send(host, player, &reply);
    }
}

/// One player's answer: every living entity in reach and in sight, nearest
/// first, so a crowd in the distance cannot crowd out the mob in front.
fn answer(host: &mut dyn ServerHost, player: PlayerRef) -> String {
    let me = player.entity();
    let (Some(level), Some(eye)) = (player.level(host), me.eye_position(host)) else {
        return String::new();
    };
    let min = [eye[0] - RANGE, eye[1] - RANGE, eye[2] - RANGE];
    let max = [eye[0] + RANGE, eye[1] + RANGE, eye[2] + RANGE];
    let Some(found) = level.entities_in(host, min, max) else {
        return String::new();
    };
    let mut rows: Vec<(f64, String)> = Vec::new();
    for entity in found {
        if entity.id() == me.id() {
            continue;
        }
        let Some(living) = host.living(entity) else {
            continue;
        };
        let Some(health) = living.health(host) else {
            continue;
        };
        if health <= 0.0 {
            continue;
        }
        let Some(distance) = entity.distance_to_sqr(host, eye) else {
            continue;
        };
        if distance > RANGE * RANGE {
            continue;
        }
        // A mob behind a wall is none of the view's business: the sight line
        // is the server's, since a client cannot clip the world here. Between
        // the two eyes, as the game's own does, so grass and water never hide
        // a mob.
        let Some(target) = entity.eye_position(host) else {
            continue;
        };
        if level.line_of_sight(host, eye, target) != Some(true) {
            continue;
        }
        // 0.5.6：这里是伤害数字用的血表，只剩 `id health` 两个字段；药水效果
        // 改走准星目标面板那条通道（`hud::answer`），只答正在看的那一具。
        rows.push((distance, format!("{} {}\n", entity.id(), health)));
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.truncate(MAX_MOBS);
    rows.into_iter().map(|(_, row)| row).collect()
}

/// After the frame's GUI: the damage numbers still in the air, whole numbers
/// as the game's own floating damage reads, fading as they climb.
pub fn draw(host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
    let Some(camera) = host.camera() else {
        return;
    };
    if crate::hud::screen_quiet(host) {
        return;
    }
    let size = event.batch.size();
    if size[0] <= 0.0 || size[1] <= 0.0 {
        return;
    }
    let eye = camera.position;
    let now = host.millis();
    let mut hurts = lock(&HURTS);
    hurts.retain(|hurt| now.saturating_sub(hurt.born) < NUMBER_MS);
    for hurt in hurts.iter() {
        let dx = hurt.at[0] - eye[0];
        let dy = hurt.at[1] - eye[1];
        let dz = hurt.at[2] - eye[2];
        if (dx * dx + dy * dy + dz * dz).sqrt() > NUMBER_REACH {
            continue;
        }
        let age = now.saturating_sub(hurt.born) as f32 / NUMBER_MS as f32;
        let Some(point) = host.project(hurt.at) else {
            continue;
        };
        if !point[0].is_finite() || !point[1].is_finite() {
            continue;
        }
        if point[0].abs() > 1.0 || point[1].abs() > 1.0 {
            continue;
        }
        let x = (point[0] + 1.0) * 0.5 * size[0];
        let y = (1.0 - point[1]) * 0.5 * size[1] - age * NUMBER_RISE;
        // A hit under half a point still says something.
        let text = format!("-{}", (hurt.amount.round() as i64).max(1));
        let width = event.batch.text_width(&text);
        let alpha = ((1.0 - age * age) * 255.0).clamp(0.0, 255.0) as u32;
        event.batch.text(
            &text,
            [x - width * 0.5, y],
            (alpha << 24) | (HURT.0 << 16) | (HURT.1 << 8) | HURT.2,
            true,
        );
    }
    drop(hurts);
}
