pub mod camera;
pub mod navigation;
pub mod timers;
pub mod weather;

#[cfg(feature = "server")]
pub use camera::CameraModule;
#[cfg(feature = "server")]
pub use navigation::NavigationModule;
#[cfg(feature = "server")]
pub use timers::TimersModule;
#[cfg(feature = "server")]
pub use weather::WeatherModule;

#[cfg(feature = "server")]
pub fn default_modules() -> Vec<std::sync::Arc<dyn mayphus::node::Module>> {
    vec![
        std::sync::Arc::new(TimersModule),
        std::sync::Arc::new(WeatherModule),
        std::sync::Arc::new(NavigationModule),
        std::sync::Arc::new(CameraModule),
    ]
}
