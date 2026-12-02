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
        (Lang::Ru, "app_title") => "Снимки экрана",
        (Lang::Uk, "app_title") => "Знімки екрана",
        (_, "app_title") => "Screenshot",

        (Lang::Ru, "subtitle") => "Сделайте снимок области, окна или экрана и отредактируйте сразу",
        (Lang::Uk, "subtitle") => "Зробіть знімок області, вікна або екрана та відредагуйте одразу",
        (_, "subtitle") => "Capture a region, window, or screen and annotate right away",

        (Lang::Ru, "mode_region") => "Область",
        (Lang::Uk, "mode_region") => "Область",
        (_, "mode_region") => "Region",

        (Lang::Ru, "mode_window") => "Окно",
        (Lang::Uk, "mode_window") => "Вікно",
        (_, "mode_window") => "Window",

        (Lang::Ru, "mode_full") => "Весь экран",
        (Lang::Uk, "mode_full") => "Весь екран",
        (_, "mode_full") => "Full Screen",

        (Lang::Ru, "desc_region") => "Выделите рамку и подправьте границы",
        (Lang::Uk, "desc_region") => "Виділіть рамку й підправте межі",
        (_, "desc_region") => "Drag to frame & resize handles",

        (Lang::Ru, "desc_window") => "Отдельное окно с прозрачной тенью",
        (Lang::Uk, "desc_window") => "Окреме вікно з прозорою тінню",
        (_, "desc_window") => "Single window with soft shadow",

        (Lang::Ru, "desc_full") => "Снимок всего рабочего стола",
        (Lang::Uk, "desc_full") => "Знімок усього робочого столу",
        (_, "desc_full") => "Entire desktop display",

        (Lang::Ru, "timer") => "Таймер",
        (Lang::Uk, "timer") => "Таймер",
        (_, "timer") => "Timer",

        (Lang::Ru, "timer_off") => "Без паузы",
        (Lang::Uk, "timer_off") => "Без паузи",
        (_, "timer_off") => "Off",

        (Lang::Ru, "include_cursor") => "Показывать курсор",
        (Lang::Uk, "include_cursor") => "Показувати курсор",
        (_, "include_cursor") => "Include pointer",

        (Lang::Ru, "auto_copy") => "Копировать в буфер",
        (Lang::Uk, "auto_copy") => "Копіювати в буфер",
        (_, "auto_copy") => "Copy to clipboard",

        (Lang::Ru, "capture_btn") => "Сделать снимок",
        (Lang::Uk, "capture_btn") => "Зробити знімок",
        (_, "capture_btn") => "Capture",

        (Lang::Ru, "recent_title") => "Недавние снимки",
        (Lang::Uk, "recent_title") => "Останні знімки",
        (_, "recent_title") => "Recent Screenshots",

        (Lang::Ru, "recent_empty") => "Снимки из ~/Pictures/Screenshots появятся здесь",
        (Lang::Uk, "recent_empty") => "Знімки з ~/Pictures/Screenshots з’являтся тут",
        (_, "recent_empty") => "Captures in ~/Pictures/Screenshots will appear here",

        (Lang::Ru, "open_folder") => "Открыть папку",
        (Lang::Uk, "open_folder") => "Відкрити теку",
        (_, "open_folder") => "Open Folder",

        (Lang::Ru, "back") => "Назад",
        (Lang::Uk, "back") => "Назад",
        (_, "back") => "Back",

        (Lang::Ru, "tool_arrow") => "Стрелка",
        (Lang::Uk, "tool_arrow") => "Стрілка",
        (_, "tool_arrow") => "Arrow",

        (Lang::Ru, "tool_rect") => "Рамка",
        (Lang::Uk, "tool_rect") => "Рамка",
        (_, "tool_rect") => "Rect",

        (Lang::Ru, "tool_pen") => "Перо",
        (Lang::Uk, "tool_pen") => "Перо",
        (_, "tool_pen") => "Pen",

        (Lang::Ru, "tool_highlight") => "Маркер",
        (Lang::Uk, "tool_highlight") => "Маркер",
        (_, "tool_highlight") => "Marker",

        (Lang::Ru, "tool_text") => "Текст",
        (Lang::Uk, "tool_text") => "Текст",
        (_, "tool_text") => "Text",

        (Lang::Ru, "tool_blur") => "Размыть",
        (Lang::Uk, "tool_blur") => "Розмити",
        (_, "tool_blur") => "Blur",

        (Lang::Ru, "tool_pixelate") => "Мозаика",
        (Lang::Uk, "tool_pixelate") => "Мозаїка",
        (_, "tool_pixelate") => "Pixelate",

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

        (Lang::Ru, "delete") => "Удалить",
        (Lang::Uk, "delete") => "Видалити",
        (_, "delete") => "Delete",

        (Lang::Ru, "apply_crop") => "Применить",
        (Lang::Uk, "apply_crop") => "Застосувати",
        (_, "apply_crop") => "Apply",

        (Lang::Ru, "reset_crop") => "Сброс",
        (Lang::Uk, "reset_crop") => "Скинути",
        (_, "reset_crop") => "Reset",

        (Lang::Ru, "place_text") => "Добавить",
        (Lang::Uk, "place_text") => "Додати",
        (_, "place_text") => "Place",

        (Lang::Ru, "text_placeholder") => "Введите подпись… (Enter)",
        (Lang::Uk, "text_placeholder") => "Введіть підпис… (Enter)",
        (_, "text_placeholder") => "Type annotation… (Enter)",

        (Lang::Ru, "status_copied") => "Скопировано в буфер обмена",
        (Lang::Uk, "status_copied") => "Скопійовано в буфер обміну",
        (_, "status_copied") => "Copied PNG to clipboard",

        (Lang::Ru, "status_saved") => "Сохранено в файл",
        (Lang::Uk, "status_saved") => "Збережено у файл",
        (_, "status_saved") => "Saved to file",

        (Lang::Ru, "status_saved_copied") => "Сохранено и скопировано",
        (Lang::Uk, "status_saved_copied") => "Збережено та скопійовано",
        (_, "status_saved_copied") => "Saved & copied to clipboard",

        (Lang::Ru, "status_cancelled") => "Снимок отменён",
        (Lang::Uk, "status_cancelled") => "Знімок скасовано",
        (_, "status_cancelled") => "Capture cancelled",

        (Lang::Ru, "status_waiting") => "Ожидание выделения…",
        (Lang::Uk, "status_waiting") => "Очікування виділення…",
        (_, "status_waiting") => "Waiting for capture…",

        (Lang::Ru, "status_failed") => "Не удалось выполнить снимок",
        (Lang::Uk, "status_failed") => "Не вдалося зробити знімок",
        (_, "status_failed") => "Capture failed",

        (Lang::Ru, "status_deleted") => "Снимок удалён",
        (Lang::Uk, "status_deleted") => "Знімок видалено",
        (_, "status_deleted") => "Screenshot deleted",

        (Lang::Ru, "shortcut_hint") => "Print / Ctrl+Shift+3 · 4 · 5",
        (Lang::Uk, "shortcut_hint") => "Print / Ctrl+Shift+3 · 4 · 5",
        (_, "shortcut_hint") => "Print / Ctrl+Shift+3 · 4 · 5",

        (Lang::Ru, "editor_hint") => "Ctrl+C копировать · Ctrl+S сохранить · Ctrl+Z отменить",
        (Lang::Uk, "editor_hint") => "Ctrl+C копіювати · Ctrl+S зберегти · Ctrl+Z скасувати",
        (_, "editor_hint") => "Ctrl+C Copy · Ctrl+S Save · Ctrl+Z Undo",

        _ => "",
    }
}
