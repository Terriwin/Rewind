# Разработка Rewind

Rust 2024, интерфейс на egui, Windows x64 с MSVC.

## Устройство

- **Захват.** На каждый экран работает свой процесс FFmpeg: `ddagrab` и аппаратный кодировщик, видео приходит по каналу. На NVIDIA и AMD кадр остаётся в видеопамяти, Intel и чужая видеокарта получают его через обычную память. Отдельный процесс нужен, чтобы сбой кодировщика не уничтожил историю.
- **История.** Сжатые секунды и упакованный PCM в памяти: `buffer.rs`, `audio.rs`, `pcm.rs`, `budget.rs`. За перезапуск захвата отвечает `health.rs`.
- **Сохранение.** `mux.rs` собирает MP4, `record.rs` пишет длинную запись на диск, `publication.rs` показывает файл только после успешной сборки.
- **Интерфейс.** `panel.rs`, `editor.rs`, `preferences.rs`, общий вид в `look.rs`, уведомления в `notify.rs`, логотип в `logo.rs`.

## Проверки

Нужен FFmpeg в PATH.

```powershell
cargo fmt --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked
cargo run --release -- --self-test --tray
```

Тесты с пометкой `ignored` используют видеокарту, рабочий стол или звук, причина указана у каждого. Длительные лежат в `soak.rs`.

- `--self-test --shots ПАПКА` проходит по всем экранам интерфейса на синтетическом видео и сохраняет снимки. Профиль не меняется.
- `--check-encoders` проверяет кодировщики без записи рабочего стола. Полезно на AMD, Intel и ноутбуках с двумя видеокартами:

```powershell
Start-Process .\rewind.exe '--check-encoders' -RedirectStandardOutput report.txt -WindowStyle Hidden -Wait; Get-Content report.txt
```

- Переменная `REWIND_INSTANCE=test` позволяет запустить пробную копию рядом с установленной. Для отдельного профиля задай ей свой `LOCALAPPDATA`.

## Сборка пакетов

Нужны Windows PowerShell 5.1 или новее и полная сборка [Gyan FFmpeg](https://www.gyan.dev/ffmpeg/builds/) 9.1 с её LICENSE и README.txt. Хеш ffmpeg.exe закреплён в скрипте.

1. Подними версию в `Cargo.toml` и добавь для неё новый ProductCode в `installer/build.ps1`.
2. Собери и проверь:

```powershell
powershell -ExecutionPolicy Bypass -File installer/build.ps1
powershell -ExecutionPolicy Bypass -File installer/verify.ps1 -Preview
```

Пакеты появятся в `dist`. Проверка сверяет их содержимое и запускает обе сборки без системного PATH.

`installer/roundtrip.ps1` по-настоящему устанавливает и удаляет пакет, поэтому работает только там, где Rewind не установлен. По умолчанию MSI не меняет PATH, для этого есть параметр `ADD_TO_PATH=1`.

## Ещё не проверено

- Windows 10 и другие сборки Windows 11, AMD, Intel, ноутбуки с двумя видеокартами.
- Влияние на FPS, эксклюзивный полноэкранный режим, физический HDR.
- Запись длиннее нескольких минут и масштаб экрана больше 100%.
- Чистая Windows и полный ручной проход установщика.
