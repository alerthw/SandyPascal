<div align="center">
<img src="launcher/assets/sunset-mark.png" width="84" alt="SandyPascal">

# SandyPascal Studio · v1.1.4 Beta

[English](README.md) &nbsp; · &nbsp; **[Скачать ZIP (v1.1.4)](https://github.com/alerthw/SandyPascal/releases/download/v1.1.4/SandyPascal-v1.1.4-win64.zip)** &nbsp; · &nbsp; [Описание релиза](https://github.com/alerthw/SandyPascal/releases/tag/v1.1.4) &nbsp; · &nbsp; [Discord](https://discord.gg/47FNPnnfDa)
</div>

> **Открытый исходный код под лицензией GPL-3.0-or-later** ([LICENSE](LICENSE)). Все источники и авторы указаны в [ATTRIBUTION.md](ATTRIBUTION.md).  
> **Репозиторий и релизы не содержат игровых файлов, защищённых ассетов, ключей или проприетарных DLL.** Потребуются собственные локально установленные файлы совместимого тайтла.

Неофициальный настольный лаунчер и адаптированный D3D12 / HLE runtime совместимости для Windows x64. Обеспечивает трансляцию инструкций для процессоров без AVX2 (Sandy Bridge / Ivy Bridge с AVX1 + SSE4.2), эмуляцию Mesh Shaders для видеокарт вроде NVIDIA Pascal, а также изолированный профиль Legacy D3D12/Wave64 для старых видеокарт.

## Обновление до v1.1.4

Распакуйте полный ZIP в новую папку (или воспользуйтесь автообновлением в лаунчере). Храните `SandyPascal.exe`, `runtime/` и `sp-probe.exe` вместе. **В `larp-shader` и `shader_cache.rs` изменено 0 байт:** ваш кэш шейдеров (`cache/pipelines/blobs/`), `meshemu` и DirectStorage сохраняются на **NVIDIA, AMD и Intel** (перекомпилируется только 1 обновлённый GI-шейдер за ~0.1 с).

### Что нового в v1.1.4 (Hotfix 3)

- **Нативная ПК-аудиосистема `tequila-sound` (полностью заменила старый HLE `AcpHal`/`chad`/`xapu`):**
  - Полный перенос нативного аудиодвижка Tequila (XMA2, Opus, свёрточный реверб, COM-прокси вывода с автофолбэком на стерео и восстановлением при переподключении устройств, `Pro Audio` MMCSS для микшера с лимитом 1 декодера на `<=16T` CPU и фикс дедлока мьютекса движка `+0x5267747`).
  - Добавлен runtime-диспетчер **AVX2+FMA / Sandy Bridge AVX1 / SSE2** в реверб-конвольвер, чтобы процессоры без AVX2 (Sandy Bridge / Ivy Bridge / Xeon v2) работали на полной SIMD-скорости без вылетов, а ранее зарезервированное аудио-ядро возвращено потокам игры (`LARP_AUDIO_BUFFER_MS=150`).
- **Исправление белых светлячков в интерьерах и ряби GI (`ambient.rs`, `34fb51b8a0312e82.compute.hlsl`):**
  - Добавлен depth-aware 3×3 деспайкер белых точек прямо в `ambient.rs` (`Role::Resolve`) и снижен порог деспайкера отражений с `0.08` до `0.004` под тёмные интерьеры с высокой автоэкспозицией (реальные лампы и тонкие силуэты не затрагиваются).
  - Добавлено пространственное bilateral-доглаживание матового GI при низкой истории (`<= 4` кадров) и темпоральная защита от diffuse/specular-светлячков в `34fb51b8a0312e82.compute.hlsl` (0% слома кэша шейдеров).
- **Исправлен скрытый потолок 15 FPS на 60 Гц при MVFG 3×/4× (`host.rs`):**
  - Возвращён `Present(0, DXGI_PRESENT_ALLOW_TEARING)` для MVFG + FSR в режиме `LARP_FG_NO_TEARING=auto` (авто-`Present(0, 0)` оставлен только для Intel XeSS / Issue #17 или вручную через `LARP_FG_NO_TEARING=1`). Исправляет баг из `v1.1.2 HF5+`, где принудительный `Present(0, 0)` на `present_queue` квантовал 4× MVFG на 60 Гц мониторе до `60 / 4 = 15 FPS`.

- **Умный контроллер VRAM `< 10 ГБ` и защита мелких категорий (`stream6.rs`, `cardmem.rs`, `pager.rs`):**
  - 5-уровневый VRAM-контроллер (`stream6.rs`, авто на `< 10 ГБ` GPU, `LARP_VRAM_GUARD=0` отключает) + адаптивный потолок 85% VRAM в `cardmem.rs` (`no_room=0, dropped=0, level=0`, снижен пик `Copies`).
  - Сохранён проверенный авто-таргет `budget / 3` (`~2430 МиБ` на 8 ГБ) плюс защита мелких категорий `16 МиБ` в `pager.rs` (исправлен регресс, где `4000 МиБ > 3977 МиБ` отключал масштабирование на 8 ГБ).
- **Анти-фриз лимит ожидания PSO и звук (`pipeline/make.rs`, `audio.rs`, `audio/device.rs`):**
  - Ожидание новых некритичных графических PSO ограничено **`8 мс/кадр`** (`LARP_PIPELINE_WAIT_MS`, по умолчанию `8`; `inf` возвращает старое поведение), compute/bake/cull остаются 100% синхронными (`PSO_STALLS = 0`).
  - Короткий `15 мкс` повтор `slot.voice.try_lock()` в `Xma::advance_read()` (снизил `xma_drained` на 86% без задержки WASAPI) + опциональный `LARP_AUDIO_FORCE_WASAPI=1`.
- **Опциональные CPU-флаги (`hooks.rs`, `run.rs`):**
  - LIFO-футекс `SysDependency` (`LARP_JOB_FUTEX=1`) и `ABOVE_NORMAL` приоритет процесса (`LARP_PC_PROCESS_PRIORITY=1`) переведены в opt-in, чтобы на загруженных 8C/16T CPU не душить `audiodg.exe` (звук), `dwm.exe` (MVFG) и `thin`-воркеры (`Hybrid38 rage_worker_cap` остаётся активным).
- **Меню паузы, маркеры карты, Ultrawide и фикс мерцания на закате (`exit_game.rs`, `mapmark.rs`, `settings.rs`, `34fb51b8a0312e82`):**
  - В меню паузы добавлен нативный пункт **Выход из игры / Exit Game** (`LARP_EXIT_GAME=0` отключает; LMB v0.9.1 / Tequila).
  - Исправлено смещение маркеров на карте паузы — метка ставится точно под курсором (`mapmark.rs`; VK v0.9.2 / Tequila).
  - Добавлено разрешение **`3840x1200`** (32:10) в F10 и автовыбор лаунчера.
  - Исправлено мерцание дальних деревьев и воды на закате + NaN/Inf-гарды в GI-шейдере `34fb51b8a0312e82.compute.hlsl` (Tequila `87203799`).

### Включено из v1.1.3

- **Звук без прерываний и `xma_drained` (`audio/device.rs`, `audio.rs`, `placement.rs`):**
  - **Подтверждённый 100 мс WASAPI-буфер:** поднят дефолт `LARP_AUDIO_DEVICE_MS` с `80` до `100 мс`, добавлен динамический перехват `IMMDevice::Activate` + `IAudioClient`/`IAudioClient2`/`IAudioClient3`, проверено вживую на Windows 11 через `xaudio2_9.dll` (`XAudio2Create` + `CreateMasteringVoice` → `asked_ms=100, refused=false`).
  - **Устранены `xma_drained` и конкуренция ядер:** выделенное аудио-ядро оставлено исключительно за `TIME_CRITICAL` микшерами игры (все 4 `HIGHEST`-воркера XMA перенесены на основную маску рабочих ядер), добавлено преддекодирование в `Xma::enable()` и безопасное экстренное додекодирование в `Xma::advance_read()` при пустом кольце.
- **Плавнее кадры и меньше фризов (`queue.rs`, `dlssfg.rs`, `shadow.rs`):**
  - **Асинхронный `larp-submit-release` (`LARP_SUBMIT_RELEASE_ASYNC=1`):** разгружает `larp-submit-ahead` от `release_held` (~4.4 мс/кадр) с сохранением строгого порядка FIFO (`Queue::held` + `RELEASING`), снижая задержки сабмитов и `gpu_frame gap`. Исправлено обновление `WAITING_LEN` в `wait_now()`.
  - **Убраны `191–595 мс` паузы `dlssfg_ms` на переходах:** в ветке `aside()` вместо синхронного `Present` + 2-секундного ожидания `p.wait()` выполняется мгновенная очистка очереди и GPU-барьер без простоя CPU.
  - **Убраны `10+ мс` паузы `OWNED_WRITERS.wait()`:** мелкие закрытия буферов (`<= 64 КиБ`) копируются сразу под `OWNED_SENDS` (~1–3 мкс), не блокируя `larp-submit-ahead` при вытеснении потока игры планировщиком Windows.
- **Строгий лимит `Copies` для 8 ГБ VRAM и нейтральные подписи GPU (`shadow.rs`, `submitzones.rs`, `menu.rs`):**
  - `Shadow::uploaded_copy()` теперь тоже соблюдает `cardmem::may_place()`, вынося избыточные копии в системную память `L0` вместо переполнения `384/512 МиБ` лимита VRAM.
  - Убраны сбивающие с толку хардкодные надписи `GTX1070Ti async` в логе и `Xeon + 1070 Ti` в F10 → `gpu_frame (async)` и `Сбаланс. (8 ГБ)` / `Balanced (8 GB)` (ключ `sandypascal_pc` в INI сохранён).

### Включено из v1.1.2 (Hotfix 8)

- **Изолированная компиляция compute-шейдеров и RDNA-фиксы для AMD (`amd_worker.rs`, `amd_branches.rs`, `pipeline/make.rs`, `emit/mod.rs`):**
  - Удалена парковка потока `Sleep(INFINITE)` в VEH-гарде (которая держала внутренний мьютекс `amdxc64.dll` и вызывала вечное зависание на 1% CPU на драйвере `32.0.21045.35002`). Вместо неё добавлен **пул изолированных дочерних процессов** (`sp-amd-compile-worker`, только на AMD, `LARP_AMD_OUT_OF_PROCESS=0` отключает): при краше `amdxc64.dll` падает только дочерний процесс, ОС мгновенно освобождает мьютексы драйвера, битый ключ сохраняется в `warm-bad.txt`, а родитель без зависаний продолжает компиляцию в новом воркере.
  - Портированы `amd_branches.rs` (`branch_on_plain_conditions` + `fold_ped_search` для `dd24ff46af3ae6ee`) и отключение `FAST_FP | FAST_MUL_LEGACY` по умолчанию **только на AMD** (`LARP_AMD_FAST_FP=1` возвращает) из `kazin1898/Larp-Navi` (GPL-3.0-or-later) — **0 изменений в DXIL на NVIDIA и Intel**.
  - Вторая `DIRECT`-очередь `present_queue` отключена по умолчанию на AMD (`LARP_DEDICATED_PRESENT_QUEUE=1` включает) для защиты RDNA 1/2 от TDR `0x887A0006` на первом кадре при сохранении `Present(0, 0)` без разрывов для MVFG.
- **Оптимизация Pascal GPU и упреждающий лимит `Copies` в VRAM (`host.rs`, `cardmem.rs`, `memory.rs`):**
  - Приоритет `present_queue` снижен с `HIGH` до **`NORMAL`** на Pascal / non-DXR GPU — MVFG остаётся плавным (`drops = 0, tardy = 0`), но больше не прерывает `GRAPHICS` посреди кадра (на RTX / Arc сохранён `HIGH`).
  - Добавлен упреждающий лимит VRAM для `Pool::Copies` на картах с бюджетом `< 10 ГБ` (`384 МиБ` для 6 ГБ / `512 МиБ` для 8 ГБ, `LARP_COPIES_CAP_MB` переопределяет) и ранняя очистка простаивающих копий — убирает рост `Copies` до `1+ ГБ`, `level = 2` и `no_room > 0`.
- **Разблокирован выбор апскейлера в F10 (`launcher/app/src/portable.rs`):**
  - Лаунчер больше не передаёт `LARP_UPSCALER` и `LARP_UPSCALER_SCALE` через переменные окружения (которые намертво блокировали F10 на свежих установках). Режим масштабирования аккуратно записывается в `settings.ini` только при отсутствии, а сам апскейлер остаётся разблокированным (автовыбор DLSS на RTX и FSR на остальных GPU).
- **Включено из Hotfix 6–7:** полноценный **Fat LTO** (`lto = "fat"`, `codegen-units = 1`, `CARGO_INCREMENTAL=0`), лимит мипов `20 МиБ/кадр`, `LARP_XMA_HOLD_MS=900`, исправленный пресет `PrettyLow` для 8 ГБ, портативный 1M descriptor heap на AMD и пропуск NVIDIA `191ecaed` / RDNA 3/4 glass prepass на AMD.

### Включено из v1.1.2 (Hotfix 1–5)

- **Выделенная высокоприоритетная D3D12-очередь показа (`PRESENT_QUEUE`) и честный GPU-пейсер для MVFG / FSR FG (`host.rs`, `dlssfg.rs`):**
  - Исправлен баг одной очереди, из-за которого на загруженных на 95% видеокартах все сгенерированные кадры MVFG 3×/4× копились за 50-мс рендером и вылетали пачкой за ~0.4 мс (счётчик показывал 50+ FPS, а монитор успевал показать только 1 кадр из 3, при `tardy = 51–117`).
  - SwapChain и показ кадров FG перенесены на отдельную `D3D12_COMMAND_QUEUE_PRIORITY_HIGH` `DIRECT`-очередь (`LARP_DEDICATED_PRESENT_QUEUE=0` отключает; для Streamline DLSS-G, Intel XeSS FG и `LARP_ONE_QUEUE=1` не затрагивается) с `Present(0, 0)` без разрывов.
  - Добавлен 3-слотовый кольцевой буфер текстур (`COMMON`) и GPU-фенс-пейсер (`SetEventOnCompletion`), который равномерно выводит `Gen(0) → Gen(1) → Kept` на экран, пока основная очередь `GRAPHICS` параллельно рисует следующий кадр игры.

- **Возврат `NO_HAZARD` на sparse-тайлах (фикс просадки FPS и `tiles = 10–11 мс` в `v1.1.2`) и немедленное применение `shadow_rendering` при старте (`sparse.rs`, `settings.rs`):**
  - **Убиты `tile_sig_us = 700–893 мс` и спайки `tiles = 10–11 мс/кадр`:** при включённом `LARP_SPARSE_NO_HAZARD=1` (NVIDIA/AMD) операции `unmaps` и `maps` снова разделены, чтобы **100% стриминговых `MAP`-батчей сохраняли `D3D12_TILE_MAPPING_FLAG_NO_HAZARD`** без синхронного барьера GPU (на Arc/Legacy с `NO_HAZARD=0` склейка сохранена).
  - **Пресет теней с первой секунды:** явное значение `shadow_rendering` из `settings.ini` (`close` / `near` / `off` / `all`) теперь сразу применяется через `set_live()` при запуске без необходимости перещёлкивать пресет в F10.

- **Исправление регрессов HF2 и сохранение всех реальных побед (`portable.rs`, `host.rs`, `draw.rs`, `run.rs`, `larp-recomp`):**
  - **Чёрный экран на Pascal исправлен:** автоматический пропуск RT-пасов (`LARP_SKIP_UNBUILT_RT`, `LARP_SKIP_RT_SHADOW_PREP`, `LARP_SKIP_DEAD_RT`) навсегда возвращён в `0` по умолчанию.
  - **Дикие статтеры при быстрой езде исправлены:** лимит `LARP_PRELUDE_UPLOADS` возвращён в `small` (`256 КиБ`) с сохранением быстрого `last_dst_raw` трекинга барьеров — крупные стриминговые заливки снова идут через асинхронную очередь копирования без `66–75 мс` провалов `prep_ms`.
  - **Мерцание моделей и лишние пересборки таблиц исправлены:** патчи `LARP_RECOMP_TUPDATE_OPT` и `LARP_ANIM_LPT_PRIO` возвращены в опциональный режим (`0` по умолчанию), `TransientTableCache` возвращён к `128` сетам (`32` пробы / `20%`), при этом сохранены быстрая AVX1-отсечка, нативные **AVX1 / SSE2** SIMD-ядра в `larp-recomp` (`core_rt.rs`, `alloc.rs`), 2-оконный GPU-профилировщик (`LARP_GPU_PASS_PROFILE=1`) и быстрая сборка **ThinLTO** (`codegen-units = 16`).

- **Фикс управления, подсказок HUD и самолёта по Numpad (`mnk.rs`, `stock-controls.txt`, `launcher`):**
  - Исправлен баг, из-за которого в машине вместо клавиши ПК отображалась круглая иконка Xbox `(X)` и не работали действия `X` (выбросить / убрать / смена оружия), когда `Handbrake = Space` забирал единственную клавишу `Space` у `X` (`X = Space, X` возвращает `[X]` в машине, `Space` остаётся ручником; `VehicleRadio = Q` больше не мешает огню из авто).
  - Добавлено полное классическое ПК-управление самолётом по Numpad: **`Num8`/`Num5`** тангаж (с запасными `Shift`/`Ctrl` для TKL/ноутбуков и защитой `VK_CLEAR` на `Num5` при выключенном NumLock) + новые **`AircraftRollLeft` (`Num4`)** и **`AircraftRollRight` (`Num6`)** вместе с `A`/`D`.
  - Исправлены реверс и «слипание» колёсика мыши при фризах, устойчивый запуск при одной битой строке в `bindings.ini`, сохранение `AutoPadLayout` при переназначении одной клавиши в F10 и баги вкладки «Управление» в лаунчере (удалён невалидный `SprintMode = toggle`, добавлены `auto` для подсказок и новые клавиши самолёта/камеры).
- **Звук без прерываний (Windows 11 `IAudioClient3`), честный `xma_busy` и плавный `MVFG` (`audio/device.rs`, `audio.rs`, `dlssfg.rs`, `xma.rs`):**
  - Перехват **обоих** методов WASAPI — `IAudioClient::Initialize` (слот 3) и **`IAudioClient3::InitializeSharedAudioStream` (слот 20)** (`LARP_AUDIO_DEVICE_MS=80 мс` по умолчанию, `0..=200 мс` в «Движок и звук»), чтобы `xaudio2_9.dll` на Windows 10/11 реально держал 80 мс буфер звуковой карты при **0% доп. нагрузки на CPU** (порт из `recompdev/tequila`, GPL-3.0-or-later).
  - Удержание буферов XMA в ОЗУ (`LARP_AUDIO_LOCK=1`, лимит 256 МиБ), `RwLock` на `Block::inputs` без сброса `HEAP_EPOCH` на каждом кадре XMA (убраны ложные `xma_busy`), однобитовые атомарные флаги, нативный **4-wide AVX1 `f64`** IMDCT (`xma.rs`) и 25-й перцентиль `recent_floor` в `MVFG` pacer против `LATE`-сбросов.
- **Убийство фризов и рост `1% low` (`heaps.rs`, `sparse.rs`, `residency.rs`, `pieces.rs`, `pipeline/make.rs`, `dlssfg.rs`):**
  - Запрещено синхронное разрушение 128 МиБ D3D12-хипов на потоке кадра при нехватке ОЗУ — освобождение вынесено на фоновый поток `larp-heap-release` (порт логики VODKA v0.9.1 / Tequila `2fa71e6d`).
  - Батчинг смешанных NULL + heap `UpdateTileMappings` в один вызов на ресурс, вынос чистки мёртвых буферов из-под лока реестра, lock-free фильтр `PendingKeys` в `residency.rs` и O(1)-пропуск фрагментированных буферов в `pieces.rs` (`e90cf957` / `b590b182`).
  - Исправлено падение числа компиляторов PSO до 1 при высоком commit headroom (`>= 4 ГБ`) на ПК с 16 ГБ ОЗУ (устраняет 500+ мс паузы `pso_wait_ms`), а также расширен запас по джиттеру в `MVFG` pacer (в разы меньше `LATE`-сбросов).
- **Видимый дождь в воздухе и обновлённая погода (`rain.rs`, `weather.rs`, `hooks.rs`):**
  - Портированы `PRECIPITATION_TAGS` (`0.2–1.0` пол интенсивности в `RAIN_FX_OVERRIDE`) — дождь теперь реально виден в воздухе, а не только на поверхностях; добавлена синхронизация `weather_mutex`, сброс зависших погодных локов и плавные 2-минутные переходы погоды (порт из `recompdev/tequila` и `larp-more-better`, GPL-3.0-or-later).
- **Умная предкомпиляция шейдеров при старте (`portable.rs`, `main.rs`, `ui`):**
  - На видеокартах NVIDIA RTX с аппаратными Mesh Shaders (`>= 8 ГБ VRAM`) снова включена полная предкомпиляция при запуске (с компактным `drawn`-прелоадом на `<= 20 ГБ ОЗУ`), чтобы пайплайны не компилировались на лету при движении по карте.
  - Во вкладку **Движок и звук** добавлен переключатель **Предкомпиляция шейдеров при старте** (`auto` / `full` / `lazy`).
- **Также включено из v1.1.1:** хирургическая рекомпиляция в Rust (`crates/larp-recomp`, 55+ функций с AVX1/SSE4.2 SIMD), AOT-оптимизации Dead-YMM/Dead-EFLAGS, покадровый лимит мипов `48 МиБ/кадр`, RTSS-устойчивый WebView2 лаунчер, фикс Ultrawide `3440×1440` и изолированный профиль Legacy D3D12/Wave64.

## Быстрый старт

1. **[Скачайте и распакуйте SandyPascal-v1.1.3-win64.zip](https://github.com/alerthw/SandyPascal/releases/download/v1.1.3/SandyPascal-v1.1.3-win64.zip)**, затем откройте `SandyPascal.exe`. Держите `runtime/` и `sp-probe.exe` рядом с лаунчером.
2. **Подключите локальную папку.** Автопоиск найдёт совместимую установку сам, либо выберите её вручную в окне **Профиль**.
3. **Нажмите «Играть».** Клавиша **F9** показывает счётчики производительности, **F10** открывает меню настроек. Язык интерфейса (**Системный**, **English**, **Русский**) применяется одновременно к лаунчеру и меню F10.

## Данные и диагностика

- Локальные профили, настройки, кэш, логи и сохранения хранятся в `%LOCALAPPDATA%\SandyPascalEdition` (предыдущие сохранения из `%LOCALAPPDATA%\Vodka-SandyPascal` подхватываются автоматически с резервной копией).
- При зацикливании загрузки используйте **Инструменты → Сбросить кэш DirectStorage** (кэш шейдеров и сохранения не затрагиваются).
- Ошибки отправляйте в [Issues](https://github.com/alerthw/SandyPascal/issues) с указанием версии Windows, CPU, GPU, драйвера и очищенных фрагментов лога (не загружайте игровые файлы и сохранения).

## Лицензия и авторы

Распространяется под **GNU GPL v3.0 or later** — см. [LICENSE](LICENSE) и [ATTRIBUTION.md](ATTRIBUTION.md). Все торговые марки принадлежат их правообладателям.
