//! 玉（叠加层）：准星目标面板与各种抬头显示。
//!
//! 准星目标面板：方块的名字、来源 mod、能挖它的工具与等级、硬度；作物的成长阶段、
//! 到下一阶段和到成熟的预计时间；生物的名字、来源、血量与护甲；箱子与熔炉的内容物。
//! 快捷栏左侧一排可拖动的护甲耐久（头盔、胸甲、护腿、靴子）。生物血条。掉落物上方的战利品
//! 光束（走 `submit_custom_geometry`）。
//!
//! 三条 ask/reply 通道都是"客户端问、服务端答"：血量、容器内容、附近掉落物都是客户端
//! 读不到或不该读的东西。本包自带全部实现，不依赖任何运行库包。

mod armor;
mod chatprobe;
mod crop;
mod durability;
mod effects;
mod enchant_notice;
mod healthbar;
mod hud;
mod inspect;
mod mobbar;
mod panel_layout;

use mod_api::{
    ClientChatReceivedEvent, ClientHost, ClientMiningPredictEvent, ClientTickPostEvent, Flow, GuiDraw, GuiRenderPostEvent,
    HealthHudEvent, Hooks, ItemTooltipEvent,
    MouseButtonPreEvent, PayloadId, Registrar, RegistrationContext, ScreenRenderPostEvent,
    ServerHost, ServerTickEvent, ServerTickPhase, SettingSpec, TouchInputEvent,
};

#[derive(Default)]
struct Overlay;

#[mod_api::horizon_mod]
impl Hooks for Overlay {
    /// 唯一一次注册：六条通道，三问三答。
    ///
    /// 0.3.5：四条全部 `optional()`，因为这个包是 `side = "client"`，进别人
    /// 的 Horizon 服时对面根本没有 hud，通道对不上就会被配置阶段踢回来
    /// （`payload_negotiation.rs` 的 `intersect`：对端缺一条非 optional 的通道
    /// 就是 `Incompatible { reason: Missing }`）。optional 只表示"对面可以没有"，
    /// 单人和局域网自建世界里对面就是自己这台，照旧一问一答。
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        let hud_ask = r.payload_handlers().registrar("1").optional().play_to_server_typed::<String>(
            PayloadId(hud::ASK_CHANNEL.to_owned()),
            hud::handle_ask,
        );
        let hud_info = r.payload_handlers().registrar("1").optional().play_to_client_typed::<String>(
            PayloadId(hud::INFO_CHANNEL.to_owned()),
            hud::handle_info,
        );
        hud::install(hud_ask, hud_info);
        let mob_ask = r.payload_handlers().registrar("1").optional().play_to_server_typed::<String>(
            PayloadId(mobbar::ASK_CHANNEL.to_owned()),
            mobbar::handle_ask,
        );
        let mob_stat = r.payload_handlers().registrar("1").optional().play_to_client_typed::<String>(
            PayloadId(mobbar::STAT_CHANNEL.to_owned()),
            mobbar::handle_stat,
        );
        mobbar::install(mob_ask, mob_stat);
        // 0.3.4：死亡点探针。加法只多一行聊天输出，不动任何面板。
        let _ = r.register_setting(
            SettingSpec::toggle("deathpoint", "死亡时记坐标", true).tooltip(
                "自己死的那一下，把死亡点打在聊天栏；服务器那个「回死亡点」按钮背后的命令也一起打出来。",
            ),
        );
        // 0.5.6：准星指向的生物，它的药水效果写进顶部信息栏。关掉就一条都不写，
        // 血量、护甲和伤害数字不受影响。
        let _ = r.register_setting(
            SettingSpec::toggle("mobdetails", "生物详细信息", true).tooltip("参考 Jade：显示幼年成长倒计时、繁殖冷却/恋爱模式、鸡下蛋、主人、马匹速度/跳跃高度/羊驼强度、村民职业等级、转化倒计时、TNT 引爆倒计时、物品展示框内容。"),
        );
        let _ = r.register_setting(
            SettingSpec::toggle("blockdetails", "方块详细信息", true).tooltip("参考 Jade：显示熔炉烧炼进度与剩余燃料、酿造进度、蜂巢内蜜蜂数量、刷怪笼生物、唱片机唱片、附魔台附魔之力，以及红石强度、中继器延迟、比较器模式、音符盒音高等方块状态信息。"),
        );
        let _ = r.register_setting(
            SettingSpec::toggle("mobeffects", "生物药水效果", true).tooltip(
                "准星指着生物时，顶部信息栏在名字下面列出它身上的药水效果：名字、等级和剩余时间，增益绿、负面红。客户端读不到别的生物的效果，只有服务端这台装了本包才列得出来。",
            ),
        );
        // 0.7.0（参考 Jade）：准星目标的距离，底部单独一行，单位米。
        let _ = r.register_setting(
            SettingSpec::toggle("distance", "显示距离", true).tooltip(
                "参考 Jade：在面板底部列出准星目标到眼睛的直线距离，方块量到方块中心、生物量到身位中心，单位格（米）。",
            ),
        );
        // 0.7.0（参考 Jade 的调试插件）：方块状态与注册名称，默认关。
        let _ = r.register_setting(
            SettingSpec::toggle("blockstates", "显示方块状态", false).tooltip(
                "参考 Jade 的「方块状态」：在面板里列出方块状态的规范串，例如 minecraft:oak_log[axis=y]。默认关，排查方块或模组数据时再打开。",
            ),
        );
        let _ = r.register_setting(
            SettingSpec::toggle("registryname", "显示注册名称", false).tooltip(
                "参考 Jade 的「注册名称」：在面板里列出注册 id，例如 minecraft:oak_log、equivalent:transmutation_table。默认关。",
            ),
        );        // 0.5.21：切换到附魔物品时，用原版物品浮窗列出这件物品的附魔。
        let _ = r.register_setting(
            SettingSpec::toggle("enchantnotice", "附魔切换提示", true).tooltip(
                "快捷栏切换到附魔物品时，在快捷栏上方用原版物品浮窗列出来它的附魔和等级（灰色，诅咒为红色，单级附魔不写等级），停留 2 秒。",
            ),
        );
        // 0.5.14：屏幕底下那排血量红心的样式。原版 = 上限高了照原版往上一层叠一行；
        // 模组样式 = 始终一行 10 颗心，行尾 ×N，超出的用另一种颜色的心盖在最左边。
        let _ = r.register_setting(
            SettingSpec::choice("healthstyle", "血条样式", ["原版", "模组样式"], 1).tooltip(
                "屏幕底下血量红心怎么画。原版：和原版一样，生命值上限每多 20 点就往上叠一行心；模组样式：始终一行 10 颗心，行尾写 ×N（满行的倍数），超出的部分用金苹果那种金心盖在最左边几颗红心上。金苹果的伤害吸收金心两种样式下都照原版排在红心上方。",
            ),
        );
        let _ = r.register_setting(
            SettingSpec::choice("durabilitystyle", "装备耐久显示", ["百分比", "数字"], 0).tooltip(
                "快捷栏旁护甲和手持工具耐久文字：百分比显示剩余百分比，数字显示剩余耐久点数；用游戏自带的字体绘制（和背包里物品数量同一套字，带阴影）。",
            ),
        );
    }

    /// 每个客户端 tick：维持三条请求的节奏。
    fn client_tick_post(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPostEvent) {
        panel_layout::tick(host);
        durability::tick(host);
        enchant_notice::tick(host);
        hud::pump(host);
        mobbar::pump(host);
        chatprobe::pump(host);
    }

    /// 0.3.4：聊天进来时先看是不是"回死亡点"那一行。
    fn client_chat_received(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut ClientChatReceivedEvent<'_>,
    ) -> Flow {
        chatprobe::on_chat(event.message);
        Flow::Continue
    }


    /// 屏幕正下方那一条：走 `health_hud` 的"替换"契约，直接接管护甲/红心/饥饿/氧气
    /// 四排；红心这一排用原版样式（`hud/heart/*` 贴图），不再自绘血条。返回 `Some` 之后
    /// 原版那四排这一帧不再画。
    fn health_hud(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut HealthHudEvent<'_>,
    ) -> Option<Vec<GuiDraw>> {
        Some(healthbar::draw(_host, event.inputs, event.wi, event.hi))
    }
    /// 界面之外的叠加：护甲耐久、血条、目标面板。
    fn gui_render_post(&self, host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
        if event.gui_hidden {
            panel_layout::hide();
            return;
        }
        durability::draw(host, event);
        mobbar::draw(host, event);
        hud::draw(host, event);
        enchant_notice::draw(host, event);
    }

    /// 触屏拖动护甲耐久 HUD。
    fn client_mining_predict(
        &self,
        host: &dyn ClientHost,
        event: &mut ClientMiningPredictEvent,
    ) -> Flow {
        hud::record_mining(host, &event.prediction);
        Flow::Continue
    }

    fn touch_input(&self, host: &mut dyn ClientHost, event: &mut TouchInputEvent) -> Flow {
        if matches!(panel_layout::touch(host, event), Flow::Cancel) {
            return Flow::Cancel;
        }
        durability::touch(host, event)
    }

    /// 桌面鼠标拖动护甲耐久 HUD。
    fn mouse_button_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut MouseButtonPreEvent,
    ) -> Flow {
        if matches!(panel_layout::mouse(host, event), Flow::Cancel) {
            return Flow::Cancel;
        }
        durability::mouse(host, event)
    }

    /// 界面打开时先记下它是哪一个：目标面板要按界面让位。
    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        hud::screen_draw(host, event);
    }

    /// 0.5.22：鼠标停在潜影盒物品上时，去掉客户端物品浮窗里用文字列出的箱内物品行，
    /// 内容只由鼠标旁的图标网格小窗显示。
    fn item_tooltip(&self, host: &dyn ClientHost, event: &mut ItemTooltipEvent<'_>) {
        hud::strip_container_tooltip(host, event);
    }

    /// 服务端 tick 末尾：回答三个问题。
    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        let ServerTickPhase::ServerTickEnd {
            world_running: true,
        } = event.phase
        else {
            return;
        };
        hud::run(host);
        mobbar::run(host);
    }
}
