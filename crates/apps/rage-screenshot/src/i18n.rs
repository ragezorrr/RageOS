#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ru,
    Uk,
}

/// Detects UI language from standard POSIX locale environment variables.
pub fn detect_lang() -> Lang {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(raw) = std::env::var(var) {
            let lower = raw.to_ascii_lowercase();
            if lower.starts_with("ru") {
                return Lang::Ru;
            }
            if lower.starts_with("uk") {
                return Lang::Uk;
            }
            if lower.starts_with("en") || lower == "c" || lower == "posix" {
                return Lang::En;
            }
        }
    }
    Lang::En
}

pub fn tr(lang: Lang, key: &str) -> &'static str {
    match (lang, key) {
        (Lang::Ru, "app_title") => "Снимок экрана",
        (Lang::Uk, "app_title") => "Знімок екрана",
        (_, "app_title") => "Screenshot",

        (Lang::Ru, "tool_arrow") => "Стрелка",
        (Lang::Uk, "tool_arrow") => "Стрілка",
        (_, "tool_arrow") => "Arrow",

        (Lang::Ru, "tool_rect") => "Рамка",
        (Lang::Uk, "tool_rect") => "Рамка",
        (_, "tool_rect") => "Rect",

        (Lang::Ru, "tool_text") => "Текст",
        (Lang::Uk, "tool_text") => "Текст",
        (_, "tool_text") => "Text",

        (Lang::Ru, "tool_blur") => "Размыть",
        (Lang::Uk, "tool_blur") => "Розмити",
        (_, "tool_blur") => "Blur",

        (Lang::Ru, "tool_crop") => "Обрезать",
        (Lang::Uk, "tool_crop") => "Обрізати",
        (_, "tool_crop") => "Crop",

        (Lang::Ru, "undo") => "Отменить",
        (Lang::Uk, "undo") => "Скасувати",
        (_, "undo") => "Undo",

        (Lang::Ru, "redo") => "Повторить",
        (Lang::Uk, "redo") => "Повторити",
        (_, "redo") => "Redo",

        (Lang::Ru, "copy") => "Копировать",
        (Lang::Uk, "copy") => "Копіювати",
        (_, "copy") => "Copy",

        (Lang::Ru, "save") => "Сохранить",
        (Lang::Uk, "save") => "Зберегти",
        (_, "save") => "Save",

        (Lang::Ru, "apply_crop") => "Применить",
        (Lang::Uk, "apply_crop") => "Застосувати",
        (_, "apply_crop") => "Apply",

        (Lang::Ru, "reset_crop") => "Сброс",
        (Lang::Uk, "reset_crop") => "Скинути",
        (_, "reset_crop") => "Reset",

        (Lang::Ru, "place_text") => "Добавить",
        (Lang::Uk, "place_text") => "Додати",
        (_, "place_text") => "Place",

        (Lang::Ru, "text_placeholder") => "Подпись… (Enter)",
        (Lang::Uk, "text_placeholder") => "Підпис… (Enter)",
        (_, "text_placeholder") => "Text… (Enter)",

        (Lang::Ru, "status_copied") => "Скопировано в буфер",
        (Lang::Uk, "status_copied") => "Скопійовано в буфер",
        (_, "status_copied") => "Copied to clipboard",

        (Lang::Ru, "status_saved_copied") => "Сохранено и скопировано",
        (Lang::Uk, "status_saved_copied") => "Збережено та скопійовано",
        (_, "status_saved_copied") => "Saved & copied",

        _ => "",
    }
}
