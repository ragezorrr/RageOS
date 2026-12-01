//! Interactive UI gallery demonstrating RageOS widgets and Light/Dark switching.

use rage_theme::{RageTheme, ThemeMode};
use rage_ui::{
    app::KeyInput, apply_theme_snapshot, run_app, ActionValue, RageApp, Rect, ThemeSnapshot,
    UiContext, Widget, WidgetAction,
};

struct GalleryApp {
    theme: RageTheme,
    selected_tab: usize,
    brightness: f32,
    volume: f32,
    wifi_enabled: bool,
    search_query: String,
    show_popover: bool,
}

impl Default for GalleryApp {
    fn default() -> Self {
        Self {
            theme: RageTheme::default(),
            selected_tab: 0,
            brightness: 0.78,
            volume: 0.55,
            wifi_enabled: true,
            search_query: String::new(),
            show_popover: false,
        }
    }
}

impl RageApp for GalleryApp {
    fn title(&self) -> &str {
        "RageOS Gallery"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Gallery"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 16.0;
        let sidebar_w = 180.0;
        let content_x = sidebar_w + 32.0;
        let content_w = (ctx.width - content_x - 20.0).max(200.0);

        let mut widgets = vec![
            Widget::Sidebar {
                rect: Rect::new(16.0, top, sidebar_w, ctx.height - top - 16.0),
                id: "nav".into(),
                items: vec![
                    "Appearance".into(),
                    "Display".into(),
                    "Sound".into(),
                    "About".into(),
                ],
                selected: self.selected_tab,
            },
            Widget::TextInput {
                rect: Rect::new(content_x, top, content_w, 34.0),
                id: "search".into(),
                text: self.search_query.clone(),
                placeholder: "Search settings...".into(),
            },
            Widget::Card {
                rect: Rect::new(content_x, top + 48.0, content_w, 210.0),
                children: vec![
                    Widget::Label {
                        rect: Rect::new(content_x + 16.0, top + 64.0, 200.0, 20.0),
                        text: "Dark Mode".into(),
                        size: 14.0,
                        secondary: false,
                    },
                    Widget::Toggle {
                        rect: Rect::new(content_x + content_w - 58.0, top + 62.0, 42.0, 24.0),
                        id: "dark_mode".into(),
                        checked: matches!(self.theme.mode, ThemeMode::Dark),
                    },
                    Widget::Label {
                        rect: Rect::new(content_x + 16.0, top + 106.0, 200.0, 20.0),
                        text: "Wi-Fi".into(),
                        size: 14.0,
                        secondary: false,
                    },
                    Widget::Toggle {
                        rect: Rect::new(content_x + content_w - 58.0, top + 104.0, 42.0, 24.0),
                        id: "wifi".into(),
                        checked: self.wifi_enabled,
                    },
                    Widget::Label {
                        rect: Rect::new(content_x + 16.0, top + 148.0, 120.0, 20.0),
                        text: "Brightness".into(),
                        size: 13.0,
                        secondary: true,
                    },
                    Widget::Slider {
                        rect: Rect::new(content_x + 120.0, top + 146.0, content_w - 138.0, 24.0),
                        id: "brightness".into(),
                        value: self.brightness,
                    },
                    Widget::Label {
                        rect: Rect::new(content_x + 16.0, top + 186.0, 120.0, 20.0),
                        text: "Volume".into(),
                        size: 13.0,
                        secondary: true,
                    },
                    Widget::Slider {
                        rect: Rect::new(content_x + 120.0, top + 184.0, content_w - 138.0, 24.0),
                        id: "volume".into(),
                        value: self.volume,
                    },
                ],
            },
            Widget::Grid {
                rect: Rect::new(content_x, top + 272.0, content_w, 40.0),
                columns: 2,
                gap: 12.0,
                cell_height: 36.0,
                children: vec![
                    Widget::Button {
                        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                        id: "toggle_popover".into(),
                        label: "Toggle Popover".into(),
                        primary: true,
                    },
                    Widget::Button {
                        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                        id: "reset".into(),
                        label: "Reset Defaults".into(),
                        primary: false,
                    },
                ],
            },
        ];

        if self.show_popover {
            widgets.push(Widget::Popover {
                rect: Rect::new(content_x + 40.0, top + 120.0, 240.0, 96.0),
                children: vec![Widget::Label {
                    rect: Rect::new(content_x + 56.0, top + 144.0, 208.0, 40.0),
                    text: "RageOS Native Wayland UI".into(),
                    size: 13.5,
                    secondary: false,
                }],
            });
        }

        widgets
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("nav", ActionValue::Index(i)) => self.selected_tab = i,
            ("dark_mode", ActionValue::Bool(dark)) => {
                self.theme.mode = if dark { ThemeMode::Dark } else { ThemeMode::Light };
            }
            ("wifi", ActionValue::Bool(v)) => self.wifi_enabled = v,
            ("brightness", ActionValue::Float(v)) => self.brightness = v,
            ("volume", ActionValue::Float(v)) => self.volume = v,
            ("toggle_popover", ActionValue::Trigger) => self.show_popover = !self.show_popover,
            ("search", ActionValue::Text(t)) => self.search_query = t,
            ("reset", ActionValue::Trigger) => *self = Self::default(),
            _ => {}
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id != "search" {
            return;
        }
        match key {
            KeyInput::Char(c) => self.search_query.push(c),
            KeyInput::Backspace => {
                self.search_query.pop();
            }
            KeyInput::Enter => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(GalleryApp::default(), 720, 460)
}
