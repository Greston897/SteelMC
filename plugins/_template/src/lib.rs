//! Шаблон плагина SteelMC — Rust, без Java, без утечек.
//! Скопируй папку `_template` в `plugins/my_plugin`, поменяй name/version
//! и `cargo build -p my_plugin --release` -> кинь .so + steel-plugin.toml в server/plugins/

use steel_api::prelude::*;
use steel_api::plugin::{Plugin, PluginContext, PluginResult};
use steel_api::command::literal;
use steel_api::permission::{Permission, PermissionDefault};

#[derive(Default)]
pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn name(&self) -> &str { "my_plugin" }
    fn version(&self) -> &str { "1.0.0" }

    fn on_load(&self, ctx: &PluginContext) -> PluginResult<()> {
        ctx.logger().info("on_load — регистрирую рецепты/блоки, пока мир не загружен");
        Ok(())
    }

    fn on_enable(&self, ctx: &PluginContext) -> PluginResult<()> {
        ctx.logger().info("on_enable — регистрирую команды, события, таски");

        // Команда /hello
        ctx.commands().register(
            literal("hello")
                .executes(|src, _| {
                    src.send_success("Привет от Steel API! 👋");
                    Ok(1)
                })
        ).map_err(|e| steel_api::plugin::PluginError::InitFailed("my_plugin".into(), e.to_string()))?;

        // Права
        ctx.permissions().register(
            Permission::new("my_plugin.hello", PermissionDefault::True)
                .with_description("разрешает /hello")
        );

        // Событие входа
        let bus = ctx.events().clone();
        bus.subscribe::<PlayerJoinEvent, _>(EventPriority::Normal, "my_plugin", |e| {
            log::info!("[my_plugin] {} зашёл, приветствие: {:?}", e.player_name, e.join_message);
            e.join_message = Some(format!("§a+ {} зашёл!", e.player_name));
        });

        // Таска каждую минуту
        ctx.scheduler().run_task_timer("my_plugin", std::time::Duration::from_secs(60), || {
            log::info!("[my_plugin] 60 секунд прошло");
        });

        // Placeholder
        struct MyExpansion;
        impl steel_api::placeholder::PlaceholderExpansion for MyExpansion {
            fn identifier(&self) -> &str { "my_plugin" }
            fn on_request(&self, _player: Option<uuid::Uuid>, params: &str) -> Option<String> {
                match params {
                    "coins" => Some("100".into()),
                    "online" => Some("1".into()),
                    _ => None,
                }
            }
        }
        ctx.placeholders().register(std::sync::Arc::new(MyExpansion));

        // BossBar
        let bar = BossBar::new(Component::text("MyPlugin Active"), BossBarColor::Green, BossBarOverlay::Progress);
        bar.set_progress(1.0);

        Ok(())
    }

    fn on_disable(&self, ctx: &PluginContext) {
        ctx.logger().info("on_disable — чищу задачи");
        ctx.scheduler().cancel_all_for("my_plugin");
    }
}

steel_api::export_plugin!(MyPlugin);

// Для cdylib — экспортируем символы, которые ищет ядро через libloading
#[no_mangle]
pub extern "C" fn _steel_create() -> *mut dyn Plugin {
    Box::into_raw(Box::new(MyPlugin))
}
#[no_mangle]
pub extern "C" fn _steel_descriptor() -> steel_api::plugin::PluginDescriptor {
    steel_api::plugin::PluginDescriptor::new("my_plugin", "1.0.0")
}
