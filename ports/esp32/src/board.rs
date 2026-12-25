// Verified from Xingzhi Cube 1.54" TFT (ESP32-S3, 16 MB Flash, 8 MB Octal PSRAM)
pub const MIC_WS: i32 = 4;
pub const MIC_BCLK: i32 = 5;
pub const MIC_DIN: i32 = 6;

pub const SPK_DOUT: i32 = 7;
pub const SPK_BCLK: i32 = 15;
pub const SPK_WS: i32 = 16;

pub const BUTTON_PTT: i32 = 0; // BOOT
pub const BUTTON_UNMUTE: i32 = 40;
pub const BUTTON_MUTE: i32 = 39;

pub const LCD_MOSI: i32 = 10;
pub const LCD_CLK: i32 = 9;
pub const LCD_DC: i32 = 8;
pub const LCD_CS: i32 = 14;
pub const LCD_RESET: i32 = 18;
pub const LCD_BACKLIGHT: i32 = 13;
pub const POWER_HOLD: i32 = 21;

pub const LCD_WIDTH: i32 = 240;
pub const LCD_HEIGHT: i32 = 240;
