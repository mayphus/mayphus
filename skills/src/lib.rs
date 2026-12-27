pub mod navigation;
pub mod timers;
pub mod weather;

#[cfg(feature = "server")]
pub use navigation::NavigationSkill;
#[cfg(feature = "server")]
pub use timers::TimersSkill;
#[cfg(feature = "server")]
pub use weather::WeatherSkill;

#[cfg(feature = "server")]
pub fn default_skills() -> Vec<std::sync::Arc<dyn mayphus::node::Skill>> {
    vec![
        std::sync::Arc::new(TimersSkill),
        std::sync::Arc::new(WeatherSkill),
        std::sync::Arc::new(NavigationSkill),
    ]
}
