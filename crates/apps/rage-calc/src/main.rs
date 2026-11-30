//! RageOS Calculator (`rage-calc`) with recursive-descent evaluator and circular keypad UI.

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, run_app, Canvas, FontCache, KeyInput, Keysym, RageApp, ThemeSnapshot,
    UiContext, UiInteraction, Widget, WidgetAction,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Digit,
    Operator,
    Accent,
}

const KEYPAD: [(&str, &str, KeyKind); 20] = [
    ("AC", "AC", KeyKind::Operator),
    ("%", "%", KeyKind::Operator),
    ("<-", "⌫", KeyKind::Operator),
    ("/", "÷", KeyKind::Operator),
    ("7", "7", KeyKind::Digit),
    ("8", "8", KeyKind::Digit),
    ("9", "9", KeyKind::Digit),
    ("*", "×", KeyKind::Operator),
    ("4", "4", KeyKind::Digit),
    ("5", "5", KeyKind::Digit),
    ("6", "6", KeyKind::Digit),
    ("-", "−", KeyKind::Operator),
    ("1", "1", KeyKind::Digit),
    ("2", "2", KeyKind::Digit),
    ("3", "3", KeyKind::Digit),
    ("+", "+", KeyKind::Operator),
    ("00", "00", KeyKind::Digit),
    ("0", "0", KeyKind::Digit),
    (".", ".", KeyKind::Digit),
    ("=", "=", KeyKind::Accent),
];

/// Evaluates an arithmetic expression supporting `+`, `-`, `*`, `/`, `%`, and parentheses.
pub fn eval_expr(input: &str) -> Result<f64, String> {
    let chars: Vec<char> = input.chars().filter(|c| !c.is_whitespace()).collect();
    let mut pos = 0usize;
    let val = parse_add_sub(&chars, &mut pos)?;
    if pos != chars.len() {
        return Err("Unexpected token".into());
    }
    Ok(val)
}

fn parse_add_sub(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let mut val = parse_mul_div(chars, pos)?;
    while let Some(&op) = chars.get(*pos) {
        if op == '+' || op == '-' {
            *pos += 1;
            let rhs = parse_mul_div(chars, pos)?;
            val = if op == '+' { val + rhs } else { val - rhs };
        } else {
            break;
        }
    }
    Ok(val)
}

fn parse_mul_div(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let mut val = parse_primary(chars, pos)?;
    while let Some(&op) = chars.get(*pos) {
        if op == '*' || op == '/' {
            *pos += 1;
            let rhs = parse_primary(chars, pos)?;
            if op == '/' && rhs.abs() < f64::EPSILON {
                return Err("Division by zero".into());
            }
            val = if op == '*' { val * rhs } else { val / rhs };
        } else {
            break;
        }
    }
    Ok(val)
}

fn parse_primary(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let mut val = match chars.get(*pos) {
        Some('(') => {
            *pos += 1;
            let inner = parse_add_sub(chars, pos)?;
            if chars.get(*pos) != Some(&')') {
                return Err("Missing ')'".into());
            }
            *pos += 1;
            inner
        }
        Some('-') => {
            *pos += 1;
            -parse_primary(chars, pos)?
        }
        Some(_) => {
            let start = *pos;
            while let Some(&c) = chars.get(*pos) {
                if c.is_ascii_digit() || c == '.' {
                    *pos += 1;
                } else {
                    break;
                }
            }
            let slice: String = chars[start..*pos].iter().collect();
            slice
                .parse::<f64>()
                .map_err(|_| String::from("Invalid number"))?
        }
        None => return Err("Empty expression".into()),
    };
    while chars.get(*pos) == Some(&'%') {
        *pos += 1;
        val *= 0.01;
    }
    Ok(val)
}

struct CalcApp {
    theme: RageTheme,
    expr: String,
    result: String,
    history: Vec<String>,
    just_evaluated: bool,
}

impl Default for CalcApp {
    fn default() -> Self {
        Self {
            theme: RageTheme::default(),
            expr: String::new(),
            result: "0".into(),
            history: Vec::new(),
            just_evaluated: false,
        }
    }
}

impl CalcApp {
    fn press_key(&mut self, k: &str) {
        match k {
            "AC" => {
                if self.expr.is_empty() {
                    self.history.clear();
                } else {
                    self.expr.clear();
                }
                self.just_evaluated = false;
                self.result = "0".into();
            }
            "<-" => {
                if self.just_evaluated {
                    self.expr.clear();
                    self.just_evaluated = false;
                } else {
                    self.expr.pop();
                }
            }
            "=" => {
                if self.expr.is_empty() {
                    return;
                }
                match eval_expr(&self.expr) {
                    Ok(v) => {
                        let formatted = if v.fract().abs() < 1e-9 {
                            format!("{}", v.round() as i64)
                        } else {
                            format!("{v:.6}").trim_end_matches('0').trim_end_matches('.').into()
                        };
                        self.history.push(format!("{} = {formatted}", self.expr));
                        if self.history.len() > 8 {
                            self.history.remove(0);
                        }
                        self.result = formatted.clone();
                        self.expr = formatted;
                        self.just_evaluated = true;
                    }
                    Err(e) => {
                        self.result = e;
                        self.just_evaluated = true;
                    }
                }
            }
            s => {
                let is_op = matches!(s, "+" | "-" | "*" | "/" | "%");
                if self.just_evaluated && !is_op {
                    self.expr.clear();
                }
                self.just_evaluated = false;
                self.expr.push_str(s);
            }
        }
    }

    fn key_geometry(&self, width: f32, height: f32) -> [(usize, f32, f32, f32); 20] {
        let pad_x = 18.0;
        let gap = 10.0;
        let cols = 4.0;
        let rows = 5.0;
        let top_area = self.theme.geometry.titlebar_height + 112.0;
        let avail_w = (width - pad_x * 2.0 - gap * (cols - 1.0)).max(120.0);
        let avail_h = (height - top_area - 16.0 - gap * (rows - 1.0)).max(90.0);
        let d = (avail_w / cols).min(avail_h / rows).floor().clamp(22.0, 62.0);
        let grid_w = d * cols + gap * (cols - 1.0);
        let grid_h = d * rows + gap * (rows - 1.0);
        let start_x = (width - grid_w) * 0.5;
        let start_y = (height - 16.0 - grid_h).max(top_area);
        let mut out = [(0, 0.0, 0.0, d); 20];
        for i in 0..20 {
            let r = (i / 4) as f32;
            let c = (i % 4) as f32;
            let cx = start_x + c * (d + gap) + d * 0.5;
            let cy = start_y + r * (d + gap) + d * 0.5;
            out[i] = (i, cx, cy, d * 0.5);
        }
        out
    }
}

impl RageApp for CalcApp {
    fn title(&self) -> &str {
        "Calculator"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Calculator"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn view(&mut self, _ctx: &UiContext) -> Vec<Widget> {
        Vec::new()
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let dark = matches!(self.theme.mode, ThemeMode::Dark);
        let top = self.theme.geometry.titlebar_height + 8.0;
        let right_x = width - 20.0;

        // 3 recent history rows right-aligned
        let hist_slice: Vec<&String> = self.history.iter().rev().take(3).collect();
        for (idx, item) in hist_slice.iter().rev().enumerate() {
            let y = top + 16.0 + idx as f32 * 18.0;
            let elided = fonts.elide_text(item, width - 36.0, 12.0, false);
            let tw = fonts.measure_width(&elided, 12.0);
            canvas.draw_text(
                fonts,
                &elided,
                (right_x - tw).max(16.0),
                y,
                12.0,
                palette.text_secondary,
            );
        }

        // Current expression & big tabular display
        let expr_str = if self.expr.is_empty() {
            "0"
        } else {
            self.expr.as_str()
        };
        let expr_elided = fonts.elide_text(expr_str, width - 36.0, 15.0, false);
        let ew = fonts.measure_width(&expr_elided, 15.0);
        canvas.draw_text(
            fonts,
            &expr_elided,
            (right_x - ew).max(16.0),
            top + 66.0,
            15.0,
            palette.text_secondary,
        );

        let res_elided = fonts.elide_text(&self.result, width - 36.0, 32.0, true);
        let rw = fonts.measure_width_tabular(&res_elided, 32.0, true);
        canvas.draw_text_tabular(
            fonts,
            &res_elided,
            (right_x - rw).max(16.0),
            top + 98.0,
            32.0,
            palette.text_primary,
            true,
        );

        // Circular beveled keys matching Calculator palette specs
        let white = Color::from_rgb_hex(0xFFFFFF);
        for (i, cx, cy, rad) in self.key_geometry(width, height) {
            let (id, sym, kind) = KEYPAD[i];
            let label = if id == "AC" && !self.expr.is_empty() {
                "C"
            } else {
                sym
            };
            let dist = ((ui.pointer_x - cx).powi(2) + (ui.pointer_y - cy).powi(2)).sqrt();
            let hovered = dist <= rad;

            let (fill, rim, fg) = match kind {
                KeyKind::Digit => {
                    let base = if dark {
                        Color::from_rgb_hex(0x5A5A5A)
                    } else {
                        Color::from_rgb_hex(0xF7F7F7)
                    };
                    let rim = if dark {
                        Color::from_rgb_hex(0x7A7A7A)
                    } else {
                        Color::from_rgb_hex(0xFFFFFF)
                    };
                    (base, rim, palette.text_primary)
                }
                KeyKind::Operator => {
                    let base = if dark {
                        Color::from_rgb_hex(0x2B2B2E)
                    } else {
                        Color::from_rgb_hex(0xEBEBEB)
                    };
                    let rim = if dark {
                        Color::from_rgb_hex(0x3E3E42)
                    } else {
                        Color::from_rgb_hex(0xF5F5F5)
                    };
                    (base, rim, palette.text_primary)
                }
                KeyKind::Accent => (
                    palette.accent,
                    palette.accent.with_alpha(0.6),
                    white,
                ),
            };

            if kind == KeyKind::Accent {
                canvas.fill_circle(cx, cy + 2.0, rad + 1.5, palette.accent.with_alpha(0.28));
            } else if !dark {
                canvas.fill_circle(cx, cy + 1.5, rad, Color::from_rgba8(0, 0, 0, 18));
            }
            canvas.fill_circle(cx, cy, rad, fill);
            canvas.stroke_circle(cx, cy, rad, 1.0, rim);
            if hovered {
                canvas.fill_circle(
                    cx,
                    cy,
                    rad,
                    if dark {
                        white.with_alpha(0.08)
                    } else {
                        Color::from_rgba8(0, 0, 0, 16)
                    },
                );
            }

            let tw = fonts.measure_width_bold(label, 17.5);
            canvas.draw_text_bold(fonts, label, cx - tw * 0.5, cy + 6.0, 17.5, fg);
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, _button: u32, width: f32, height: f32) -> bool {
        for (i, cx, cy, rad) in self.key_geometry(width, height) {
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            if dist <= rad {
                self.press_key(KEYPAD[i].0);
                return true;
            }
        }
        false
    }

    fn on_shortcut_key(&mut self, sym: Keysym, _ctrl: bool) -> bool {
        if sym == Keysym::Escape {
            self.press_key("AC");
            return true;
        }
        false
    }

    fn on_action(&mut self, _action: WidgetAction) {}

    fn on_text_input(&mut self, _input_id: &str, key: KeyInput) {
        match key {
            KeyInput::Char(c) if "0123456789.+-*/()%".contains(c) => {
                self.press_key(&c.to_string());
            }
            KeyInput::Char('=') => self.press_key("="),
            KeyInput::Backspace => self.press_key("<-"),
            KeyInput::Enter => self.press_key("="),
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(CalcApp::default(), 300, 472)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_operator_precedence_and_parentheses() {
        assert_eq!(eval_expr("2 + 3 * (4 + 1)").unwrap(), 17.0);
        assert_eq!(eval_expr("50% + 1.5").unwrap(), 2.0);
        assert!(eval_expr("10 / 0").is_err());
    }

    #[test]
    fn digit_resets_after_equals_and_operator_chains() {
        let mut calc = CalcApp::default();
        calc.press_key("2");
        calc.press_key("+");
        calc.press_key("3");
        calc.press_key("=");
        assert_eq!(calc.result, "5");
        assert_eq!(calc.expr, "5");

        // Operator after '=' chains onto evaluated result
        calc.press_key("*");
        calc.press_key("4");
        calc.press_key("=");
        assert_eq!(calc.result, "20");

        // Digit after '=' starts fresh expression
        calc.press_key("7");
        assert_eq!(calc.expr, "7");
    }
}
