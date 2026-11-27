//! Languages and live UI translations for `rage-installer`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallerLanguage {
    pub code: &'static str,
    pub locale: &'static str,
    pub native_name: &'static str,
}

/// Supported installer languages shown on the language selection page.
pub const LANGUAGES: &[InstallerLanguage] = &[
    InstallerLanguage {
        code: "en_US",
        locale: "en_US.UTF-8",
        native_name: "English",
    },
    InstallerLanguage {
        code: "ru_RU",
        locale: "ru_RU.UTF-8",
        native_name: "Русский",
    },
    InstallerLanguage {
        code: "uk_UA",
        locale: "uk_UA.UTF-8",
        native_name: "Українська",
    },
];

/// Resolves a locale/language tag (e.g. `ru_RU.UTF-8`, `uk_UA`, `en`) to an index in [`LANGUAGES`].
pub fn installer_language_for(code: &str) -> usize {
    let base = code.split('.').next().unwrap_or(code).trim();
    let base = base.split('@').next().unwrap_or(base);
    let normalized = base.replace('-', "_");
    let lang = normalized
        .split('_')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    for (idx, candidate) in LANGUAGES.iter().enumerate() {
        let prefix = candidate.code.split('_').next().unwrap_or(candidate.code);
        if candidate.code.eq_ignore_ascii_case(&normalized) || prefix == lang {
            return idx;
        }
    }
    0
}

/// Detects the current session language from environment variables (`LC_ALL`, `LC_MESSAGES`, `LANG`).
pub fn session_language() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed != "C" && trimmed != "POSIX" && trimmed != "C.UTF-8" {
                return trimmed.to_string();
            }
        }
    }
    "en_US".to_string()
}

/// Replaces `{key}` placeholders in a translated format string.
pub fn fmt(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (key, val) in args {
        out = out.replace(&format!("{{{key}}}"), val);
    }
    out
}

/// Translates a key into the selected language (`lang_code` from [`InstallerLanguage::code`]).
pub fn tr(lang_code: &str, key: &'static str) -> &'static str {
    match lang_code {
        "ru_RU" => tr_ru(key).unwrap_or(key),
        "uk_UA" => tr_uk(key).unwrap_or(key),
        _ => key,
    }
}

fn tr_ru(key: &str) -> Option<&'static str> {
    Some(match key {
        "Install RageOS" => "Установить RageOS",
        "Continue" => "Продолжить",
        "Back" => "Назад",
        "Try RageOS" => "Попробовать RageOS",
        "Partition Manually" => "Разметить вручную",
        "Install" => "Установить",
        "Erase Disk and Install" => "Стереть диск и установить",
        "Keep Trying" => "Продолжить без перезагрузки",
        "Close" => "Закрыть",
        "Restart Now" => "Перезагрузить сейчас",
        "Try Again" => "Повторить попытку",
        "Choose Your Language" => "Выберите язык",
        "The installer and the installed system use this language." => {
            "Этот язык будет использоваться в установщике и в установленной системе."
        }
        "Welcome to RageOS" => "Добро пожаловать в RageOS",
        "Try RageOS without changing your computer, or install it now." => {
            "Попробуйте RageOS, ничего не меняя на компьютере, или установите систему сейчас."
        }
        "Choose a Disk" => "Выберите диск",
        "RageOS uses the whole disk. Everything on it will be erased." => {
            "RageOS займет весь диск. Все данные на нем будут стерты."
        }
        "Too small, needs {size}" => "Слишком мал, нужно {size}",
        "No disk was found to install on." => "Не найден диск для установки.",
        "The disks cannot be listed: {error}" => "Не удается получить список дисков: {error}",
        "Partition the Disk" => "Разметка диска",
        "Nothing changes on {disk} until you install." => {
            "До начала установки на диске {disk} ничего не изменится."
        }
        "The partitions cannot be read: {error}" => "Не удается прочитать разделы: {error}",
        "Partition" => "Раздел",
        "File system" => "Файловая система",
        "Use as" => "Назначение",
        "Size" => "Размер",
        "Free space" => "Свободное место",
        "New partition" => "Новый раздел",
        "Format" => "Форматирование",
        "Not used" => "Не используется",
        "{mount} (system)" => "{mount} (система)",
        "{mount} (EFI system)" => "{mount} (системный раздел EFI)",
        "Swap" => "Подкачка (swap)",
        "BIOS boot" => "BIOS boot",
        "New Partition Table" => "Новая таблица разделов",
        "Add…" => "Добавить…",
        "Edit…" => "Изменить…",
        "Delete" => "Удалить",
        "Create a new partition table?" => "Создать новую таблицу разделов?",
        "Every partition on {disk} will be deleted when RageOS is installed." => {
            "При установке RageOS все разделы на диске {disk} будут удалены."
        }
        "Add Partition" => "Добавление раздела",
        "New Partition" => "Новый раздел",
        "Format this partition" => "Форматировать этот раздел",
        "Cancel" => "Отмена",
        "Add" => "Добавить",
        "Save" => "Сохранить",
        "The disk has no partition table. Create one first." => {
            "На диске нет таблицы разделов. Сначала создайте ее."
        }
        "A disk with an MBR partition table holds at most four partitions." => {
            "Диск с таблицей разделов MBR может содержать не более четырех разделов."
        }
        "“{mount}” is not a mount point the system can use." => {
            "«{mount}» не является точкой монтирования, которую может использовать система."
        }
        "Two partitions are given “{mount}”." => "Точка монтирования «{mount}» назначена двум разделам.",
        "Only a disk with a GPT partition table needs a BIOS boot partition." => {
            "Раздел BIOS boot нужен только на диске с таблицей разделов GPT."
        }
        "Only a new partition, or one made for it, can be the BIOS boot partition." => {
            "Разделом BIOS boot может быть только новый раздел или раздел, созданный для этого."
        }
        "The partition for “{mount}” must be formatted." => {
            "Раздел для «{mount}» необходимо отформатировать."
        }
        "“{type}” cannot be used for “{mount}”." => "«{type}» нельзя использовать для «{mount}».",
        "The partition for “{mount}” holds no file system; format it to use it there." => {
            "На разделе для «{mount}» нет файловой системы. Отформатируйте его, чтобы использовать для этого."
        }
        "The partition for “{mount}” holds “{type}”; format it to use it there." => {
            "На разделе для «{mount}» файловая система «{type}». Отформатируйте его, чтобы использовать для этого."
        }
        "Choose a partition for the system: give one the mount point “{mount}”." => {
            "Выберите раздел для системы: назначьте одному из разделов точку монтирования «{mount}»."
        }
        "The partition for “{mount}” needs at least {size} GB." => {
            "Разделу для «{mount}» нужно не менее {size} GB."
        }
        "Choose an EFI system partition: give one the mount point “{mount}”." => {
            "Выберите системный раздел EFI: назначьте одному из разделов точку монтирования «{mount}»."
        }
        "The EFI system partition needs at least 32 MB." => {
            "Системному разделу EFI нужно не менее 32 MB."
        }
        "Add a 1 MB partition used as BIOS boot, for the boot loader." => {
            "Добавьте для загрузчика раздел размером 1 MB с назначением BIOS boot."
        }
        "Create Your Account" => "Создайте учетную запись",
        "This account can change settings and install software." => {
            "С этой учетной записью можно менять настройки и устанавливать программы."
        }
        "Full name" => "Полное имя",
        "User name" => "Имя пользователя",
        "Computer name" => "Имя компьютера",
        "Password" => "Пароль",
        "Verify" => "Повторите",
        "Required" => "Обязательно",
        "A user name starts with a lower-case letter and uses only a–z, 0–9, “-” and “_”." => {
            "Имя пользователя должно начинаться со строчной буквы и может содержать только a–z, 0–9, «-» и «_»."
        }
        "“{name}” is taken by the system. Choose another user name." => {
            "Имя «{name}» занято системой. Выберите другое имя пользователя."
        }
        "A computer name uses only letters, digits and hyphens, and does not start or end with a hyphen." => {
            "Имя компьютера может содержать только буквы, цифры и дефисы и не может начинаться или заканчиваться дефисом."
        }
        "The passwords do not match." => "Пароли не совпадают.",
        "Choose Your Time Zone" => "Выберите часовой пояс",
        "The clock follows the time zone. You can change it later in Settings." => {
            "Часы показывают время выбранного часового пояса. Его можно изменить позже в Настройках."
        }
        "Search for a city or country" => "Поиск города или страны",
        "No Results" => "Нет результатов",
        "Ready to Install" => "Все готово к установке",
        "Check your choices. Go back to change any of them." => {
            "Проверьте выбранные параметры. Чтобы что-то изменить, вернитесь назад."
        }
        "Partitioned manually, {disk}" => "Ручная разметка, {disk}",
        "No existing partition is erased." => "Существующие разделы не будут стерты.",
        "Everything on {disk} will be erased. This cannot be undone." => {
            "Все данные на диске {disk} будут стерты. Это действие нельзя отменить."
        }
        "Every partition on {disk} will be deleted. This cannot be undone." => {
            "Все разделы на диске {disk} будут удалены. Это действие нельзя отменить."
        }
        "Everything on {partitions} will be erased. This cannot be undone." => {
            "Все данные на разделах {partitions} будут стерты. Это действие нельзя отменить."
        }
        "Installing RageOS" => "Установка RageOS",
        "Keep the computer on until the installation is complete." => {
            "Не выключайте компьютер до завершения установки."
        }
        "Preparing the disk…" => "Подготовка диска…",
        "Copying the system…" => "Копирование системы…",
        "Setting up your account and settings…" => "Настройка учетной записи и параметров…",
        "Installing the boot loader…" => "Установка загрузчика…",
        "Finishing…" => "Завершение…",
        "RageOS Is Installed" => "Установка RageOS завершена",
        "Restart the computer and remove the installation medium to start using RageOS." => {
            "Чтобы начать работу с RageOS, перезагрузите компьютер и извлеките установочный носитель."
        }
        "The Installation Failed" => "Не удалось выполнить установку",
        "RageOS could not be installed. The details are in {path}." => {
            "Не удалось установить RageOS. Подробности — в файле {path}."
        }
        _ => return None,
    })
}

fn tr_uk(key: &str) -> Option<&'static str> {
    Some(match key {
        "Install RageOS" => "Встановити RageOS",
        "Continue" => "Продовжити",
        "Back" => "Назад",
        "Try RageOS" => "Спробувати RageOS",
        "Partition Manually" => "Розмітити вручну",
        "Install" => "Встановити",
        "Erase Disk and Install" => "Стерти диск і встановити",
        "Keep Trying" => "Продовжити без перезавантаження",
        "Close" => "Закрити",
        "Restart Now" => "Перезавантажити зараз",
        "Try Again" => "Спробувати ще раз",
        "Choose Your Language" => "Виберіть мову",
        "The installer and the installed system use this language." => {
            "Ця мова використовуватиметься у встановлювачі та у встановленій системі."
        }
        "Welcome to RageOS" => "Ласкаво просимо до RageOS",
        "Try RageOS without changing your computer, or install it now." => {
            "Спробуйте RageOS, нічого не змінюючи на комп’ютері, або встановіть систему зараз."
        }
        "Choose a Disk" => "Виберіть диск",
        "RageOS uses the whole disk. Everything on it will be erased." => {
            "RageOS займе весь диск. Усі дані на ньому буде стерто."
        }
        "Too small, needs {size}" => "Замалий, потрібно {size}",
        "No disk was found to install on." => "Не знайдено диска для встановлення.",
        "The disks cannot be listed: {error}" => "Не вдається отримати список дисків: {error}",
        "Partition the Disk" => "Розмітка диска",
        "Nothing changes on {disk} until you install." => {
            "До початку встановлення на диску {disk} нічого не зміниться."
        }
        "The partitions cannot be read: {error}" => "Не вдається прочитати розділи: {error}",
        "Partition" => "Розділ",
        "File system" => "Файлова система",
        "Use as" => "Призначення",
        "Size" => "Розмір",
        "Free space" => "Вільне місце",
        "New partition" => "Новий розділ",
        "Format" => "Форматування",
        "Not used" => "Не використовується",
        "{mount} (system)" => "{mount} (система)",
        "{mount} (EFI system)" => "{mount} (системний розділ EFI)",
        "Swap" => "Підкачка (swap)",
        "BIOS boot" => "BIOS boot",
        "New Partition Table" => "Нова таблиця розділів",
        "Add…" => "Додати…",
        "Edit…" => "Змінити…",
        "Delete" => "Видалити",
        "Create a new partition table?" => "Створити нову таблицю розділів?",
        "Every partition on {disk} will be deleted when RageOS is installed." => {
            "Під час встановлення RageOS усі розділи на диску {disk} буде видалено."
        }
        "Add Partition" => "Додавання розділу",
        "New Partition" => "Новий розділ",
        "Format this partition" => "Форматувати цей розділ",
        "Cancel" => "Скасувати",
        "Add" => "Додати",
        "Save" => "Зберегти",
        "The disk has no partition table. Create one first." => {
            "На диску немає таблиці розділів. Спочатку створіть її."
        }
        "A disk with an MBR partition table holds at most four partitions." => {
            "Диск із таблицею розділів MBR може містити не більше чотирьох розділів."
        }
        "“{mount}” is not a mount point the system can use." => {
            "«{mount}» не є точкою монтування, яку може використовувати система."
        }
        "Two partitions are given “{mount}”." => "Точку монтування «{mount}» призначено двом розділам.",
        "Only a disk with a GPT partition table needs a BIOS boot partition." => {
            "Розділ BIOS boot потрібен лише на диску з таблицею розділів GPT."
        }
        "Only a new partition, or one made for it, can be the BIOS boot partition." => {
            "Розділом BIOS boot може бути лише новий розділ або розділ, створений для цього."
        }
        "The partition for “{mount}” must be formatted." => {
            "Розділ для «{mount}» необхідно відформатувати."
        }
        "“{type}” cannot be used for “{mount}”." => "«{type}» не можна використовувати для «{mount}».",
        "The partition for “{mount}” holds no file system; format it to use it there." => {
            "На розділі для «{mount}» немає файлової системи. Відформатуйте його, щоб використати."
        }
        "The partition for “{mount}” holds “{type}”; format it to use it there." => {
            "На розділі для «{mount}» файлова система «{type}». Відформатуйте його, щоб використати."
        }
        "Choose a partition for the system: give one the mount point “{mount}”." => {
            "Виберіть розділ для системи: призначте одному з розділів точку монтування «{mount}»."
        }
        "The partition for “{mount}” needs at least {size} GB." => {
            "Розділу для «{mount}» потрібно щонайменше {size} GB."
        }
        "Choose an EFI system partition: give one the mount point “{mount}”." => {
            "Виберіть системний розділ EFI: призначте одному з розділів точку монтування «{mount}»."
        }
        "The EFI system partition needs at least 32 MB." => {
            "Системному розділу EFI потрібно щонайменше 32 MB."
        }
        "Add a 1 MB partition used as BIOS boot, for the boot loader." => {
            "Додайте для завантажувача розділ розміром 1 MB із призначенням BIOS boot."
        }
        "Create Your Account" => "Створіть обліковий запис",
        "This account can change settings and install software." => {
            "Із цим обліковим записом можна змінювати налаштування та встановлювати програми."
        }
        "Full name" => "Повне ім’я",
        "User name" => "Ім’я користувача",
        "Computer name" => "Ім’я комп’ютера",
        "Password" => "Пароль",
        "Verify" => "Повторіть",
        "Required" => "Обов’язково",
        "A user name starts with a lower-case letter and uses only a–z, 0–9, “-” and “_”." => {
            "Ім’я користувача має починатися з малої літери та містити лише a–z, 0–9, «-» і «_»."
        }
        "“{name}” is taken by the system. Choose another user name." => {
            "Ім’я «{name}» зайняте системою. Виберіть інше ім’я користувача."
        }
        "A computer name uses only letters, digits and hyphens, and does not start or end with a hyphen." => {
            "Ім’я комп’ютера може містити лише літери, цифри й дефіси та не може починатися або закінчуватися дефісом."
        }
        "The passwords do not match." => "Паролі не збігаються.",
        "Choose Your Time Zone" => "Виберіть часовий пояс",
        "The clock follows the time zone. You can change it later in Settings." => {
            "Годинник показує час вибраного часового поясу. Його можна змінити пізніше в Налаштуваннях."
        }
        "Search for a city or country" => "Пошук міста або країни",
        "No Results" => "Немає результатів",
        "Ready to Install" => "Усе готово до встановлення",
        "Check your choices. Go back to change any of them." => {
            "Перевірте вибрані параметри. Щоб щось змінити, поверніться назад."
        }
        "Partitioned manually, {disk}" => "Ручна розмітка, {disk}",
        "No existing partition is erased." => "Наявні розділи не буде стерто.",
        "Everything on {disk} will be erased. This cannot be undone." => {
            "Усі дані на диску {disk} буде стерто. Цю дію не можна скасувати."
        }
        "Every partition on {disk} will be deleted. This cannot be undone." => {
            "Усі розділи на диску {disk} буде видалено. Цю дію не можна скасувати."
        }
        "Everything on {partitions} will be erased. This cannot be undone." => {
            "Усі дані на розділах {partitions} буде стерто. Цю дію не можна скасувати."
        }
        "Installing RageOS" => "Встановлення RageOS",
        "Keep the computer on until the installation is complete." => {
            "Не вимикайте комп’ютер до завершення встановлення."
        }
        "Preparing the disk…" => "Підготовка диска…",
        "Copying the system…" => "Копіювання системи…",
        "Setting up your account and settings…" => "Налаштування облікового запису й параметрів…",
        "Installing the boot loader…" => "Встановлення завантажувача…",
        "Finishing…" => "Завершення…",
        "RageOS Is Installed" => "RageOS встановлено",
        "Restart the computer and remove the installation medium to start using RageOS." => {
            "Щоб почати роботу з RageOS, перезавантажте комп’ютер і вийміть інсталяційний носій."
        }
        "The Installation Failed" => "Не вдалося виконати встановлення",
        "RageOS could not be installed. The details are in {path}." => {
            "Не вдалося встановити RageOS. Подробиці — у файлі {path}."
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_locale_codes() {
        assert_eq!(LANGUAGES.len(), 3);
        assert_eq!(LANGUAGES[installer_language_for("en_US.UTF-8")].code, "en_US");
        assert_eq!(LANGUAGES[installer_language_for("ru_RU.UTF-8")].code, "ru_RU");
        assert_eq!(LANGUAGES[installer_language_for("uk_UA.UTF-8")].code, "uk_UA");
        assert_eq!(LANGUAGES[installer_language_for("uk")].code, "uk_UA");
        assert_eq!(LANGUAGES[installer_language_for("unknown")].code, "en_US");
    }

    #[test]
    fn translates_russian_and_ukrainian_with_placeholders() {
        assert_eq!(tr("ru_RU", "Choose Your Language"), "Выберите язык");
        assert_eq!(tr("uk_UA", "Choose Your Language"), "Виберіть мову");
        assert_eq!(
            fmt(tr("uk_UA", "Too small, needs {size}"), &[("size", "12.0\u{00a0}GB")]),
            "Замалий, потрібно 12.0\u{00a0}GB"
        );
    }
}
