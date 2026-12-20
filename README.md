# DayVector

DayVector — личный планировщик с нативным Android-клиентом на Rust и локальным хранением задач. Сервер можно развернуть у себя для синхронизации нескольких устройств и подключения Hermes.

**Ранний доступ.** [Скачать APK для Android 9+ ARM64](https://github.com/MisterReds/DayVector/releases/latest) или добавить в Obtainium адрес `https://github.com/MisterReds/DayVector`. На физическом телефоне приёмка ещё не закончена. [План до 1.0](planner/docs/ROADMAP.md).

В 0.8.10 ассистент [ищет по всем строкам выбранных таблиц SQLite](planner/docs/ARCHIVES.md). Нажмите **«+» в чате**, выберите базу или ZIP, отметьте таблицы и нажмите **«Готово»**. Можно задать несколько вопросов подряд. Крестик на карточке отключает базу для следующих сообщений.

С 0.8.7 [ассистент запоминает модель](planner/docs/ASSISTANT-STARTUP.md). Контекст планировщика доступен через «План и заметки».

В 0.8.6 [диктовка без таймера](planner/docs/LONG-DICTATION.md) работает параллельно с записью.
Выберите модель один раз в «Ассистент → ⋯». Нажатие микрофона сразу начинает запись.
Держите чат открытым до окончания диктовки. Нажмите «В текст», проверьте черновик
и отправьте его, когда будете готовы.

В сборке 15 GigaAM может начать распознавание в паузе перед остановкой записи.
[Условия и замеры](planner/docs/DICTATION.md#ранний-запуск-gigaam).

В 0.8.5 ускорена обработка Whisper Tiny с прежними весами (26 МБ).
Уже скачанная GigaAM продолжит работать. Для новых установок размер
загрузки GigaAM уменьшен с 272 до 183 МБ.

В 0.8.4 появился [выбор способа диктовки](planner/docs/DICTATION.md).
Распознавание на русском выполняется
на телефоне без оплаты API. Остались доступны Whisper Tiny и ввод с клавиатуры.
Можно открыть официальное приложение ChatGPT и перенести расшифровку вручную.

В 0.8.2 [ассистент предлагает задачи и переносы](planner/docs/ASSISTANT-ACTIONS.md). На экране дня откройте значок диалога и выберите план или задачи в «План и заметки». Запись происходит только после выбора пунктов и нажатия «Применить выбранное». Файл можно передать через «Поделиться → DayVector · Ассистент». [Вход через ChatGPT и данные чата](planner/docs/ASSISTANT.md). Реальный вход зависит от доступности OpenAI и пока не подтверждён в тестовой сети.

В 0.7.0 появилась [база знаний](planner/docs/KNOWLEDGE.md) для заметок, целей и правил. С версии 0.6.0 доступны [календарь на месяц и напоминания](planner/docs/MONTH.md), [повторы](planner/docs/REPEAT.md), [быстрый ввод](planner/docs/DAWN.md) и [планирование недели](planner/docs/WEEK.md). Перед обновлением до 0.7 сделайте экспорт задач в настройках. Старая версия не откроет обновлённую базу.

## Сборка

- Rust закреплён в `planner/rust-toolchain.toml`. Проектные зависимости зафиксированы в lock-файлах; при первой сборке может понадобиться их загрузка.
- **Android ARM64:** установите Android SDK Platform 35, Build Tools 35.0.0, NDK, JDK и Rust target `aarch64-linux-android`. На Linux x86-64 понадобятся также Python 3, OpenSSL и zip. Настройте `ANDROID_HOME`, `ANDROID_NDK_ROOT` и `JAVA_HOME`, затем из корня выполните:

  ~~~sh
  (cd planner && cargo fetch --locked --target aarch64-linux-android)
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
  bash planner/apps/android-native/build-candidate.sh preview ./dayvector-preview.apk
  ~~~

  Эта команда использует тестовый ключ и отдельный идентификатор приложения. Она не обновляет существующую продуктовую установку. Не используйте одноразовый тестовый ключ для долговременного обновления.
- **Linux:** `(cd planner && cargo build --locked --release --manifest-path apps/server/Cargo.toml)`. Для локального запуска, резервных копий и закрытого HTTPS используйте [инструкцию сервера](planner/deploy/README.md).
- [Android: проверки и выпуск](planner/apps/android-native/README.md) · [Перенос задач](planner/docs/LOCAL-PORTABILITY-V1.md) · [Hermes](planner/integrations/hermes/README.md) · [Первый мод](planner/docs/MOD-AUTHOR-QUICKSTART.md) · [Архитектура](planner/ARCHITECTURE.md).

Текущий Android-клиент — `planner/apps/android-native`. Исторические Slint- и IME-эксперименты из исходного снимка исключены. Код приложения написан на Rust. Один служебный DEX для возврата из выбора файлов создаётся [генератором на Rust](planner/tools/activity-dex/src/main.rs). Исходников Java/Kotlin и WebView нет.

## Лицензия

Собственный код и документация DayVector — [MIT](LICENSE). Это не перелицензирует сторонние компоненты. Для серверного пакета скрипт сборки формирует отдельную ведомость лицензий зависимостей Cargo. Перед распространением Android APK нужна отдельная проверка уведомлений для фактического состава бинарника.
