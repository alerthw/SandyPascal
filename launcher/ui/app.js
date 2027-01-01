(() => {
  'use strict';

  // Promise bridge to native Rust wry IPC
  let nextId = 1;
  const pending = new Map();
  window.__spResolve = (msg) => {
    const entry = pending.get(msg.id);
    if (!entry) return;
    pending.delete(msg.id);
    if (msg.ok) entry.resolve(msg.data);
    else entry.reject(new Error(msg.error || 'Ошибка'));
  };

  function invoke(cmd, payload = {}) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      window.ipc.postMessage(JSON.stringify({ id, cmd, payload }));
    });
  }

  // Complete Russian translations for available F10 settings
  const RU_F10 = {
    resolution: ['Разрешение экрана', 'Выходное разрешение рендера окна', 'picture'],
    display_mode: ['Режим окна', 'Без рамок (Direct Flip) или стандартное окно', 'picture'],
    hdr: ['HDR10', 'Вывод BT.2020 PQ (требуется HDR в Windows)', 'picture'],
    frame_rate: ['Лимит FPS', 'Целевая частота кадров и шаг игровых часов', 'picture'],
    upscaler: ['Апскейлер', 'FSR 3.1 / DLSS / XeSS или стандартный рендер игры', 'picture'],
    upscaler_mode: ['Режим апскейлера', 'Масштаб внутреннего рендера', 'picture'],
    upscaler_sharpening: ['Резкость апскейлера', 'Сила фильтра RCAS / CAS', 'picture'],
    upscaler_sharpener: ['Фильтр резкости DLSS', 'AMD RCAS или контрастный CAS', 'picture'],
    ray_reconstruction: ['DLSS Ray Reconstruction', 'Нейроденойзер отражений (RTX)', 'picture'],
    frame_generation: ['Генерация кадров', 'Множитель кадров (2x / 3x / 4x)', 'picture'],
    frame_generator: ['Генератор кадров', 'MVFG (для GTX Pascal), FSR, DLSS или XeSS', 'picture'],
    reflex: ['NVIDIA Reflex', 'Снижение задержки ввода', 'picture'],
    texture_detail: ['Детализация текстур (VRAM)', 'Снижение мипов на 1–2 уровня для экономии видеопамяти', 'textures'],
    depth_of_field: ['Глубина резкости (DoF)', 'Размытие фона и фокусировка', 'picture'],
    first_person: ['Вид от первого лица', 'Переключение камеры от первого лица', 'picture'],
    vignette: ['Виньетка', 'Затемнение по углам экрана', 'picture'],
    aim_vignette: ['Виньетка прицела', 'Затемнение при прицеливании', 'picture'],
    dark_edges: ['Тёмные края экрана', 'Краевой градиент постпроцесса', 'picture'],
    heat_haze: ['Марево жары', 'Искажение воздуха от зноя', 'picture'],
    draw_scale: ['Дальность отрисовки (Draw Scale)', 'Глобальный множитель дальности мира', 'world'],
    crowd_density: ['Плотность пешеходов', 'Количество NPC на улицах', 'world'],
    traffic_density: ['Плотность трафика', 'Количество машин на дорогах', 'world'],
    scaling_mode: ['Режим масштабирования движка', 'Внутренний делитель рендера', 'picture'],
    taa: ['Сглаживание TAA', 'Уровень временного сглаживания', 'picture'],
    motion_blur: ['Размытие в движении', 'Motion Blur камеры и объектов', 'picture'],
    motion_blur_limit: ['Лимит Motion Blur', 'Максимальный радиус размытия', 'picture'],
    motion_blur_scale: ['Сила Motion Blur', 'Множитель эффекта размытия', 'picture'],
    gamma: ['Гамма', 'Яркость и гамма-кривая изображения', 'picture'],
    sync_interval: ['Вертикальная синхронизация', 'Интервал V-Sync (0 = выкл)', 'picture'],
    shadow_rendering: ['Каскады теней солнца', 'Все, только близкие или выключить дальние', 'lighting'],
    sun_shadow_tile_cap: ['Лимит тайла теней солнца', 'Максимальный размер тайла карты теней', 'lighting'],
    desired_fps: ['Целевой FPS движка', 'Внутренний таргет планировщика игры', 'picture'],
    directional_shadow_quality: ['Качество теней солнца', 'Детализация направленных теней', 'lighting'],
    global_illumination_quality: ['Глобальное освещение (GI)', 'Качество ScreenProbes / GI', 'lighting'],
    graphics_quality_preset: ['Базовый пресет графики', 'Внутренний пресет движка (0–3)', 'picture'],
    lighting_quality: ['Качество освещения', 'Проходы локального и прямого света', 'lighting'],
    lighting_preset: ['Пресет освещения (День / Ночь)', 'Живой пресет непрямого света ambient-live.txt', 'lighting'],
    local_shadow_quality: ['Качество локальных теней', 'Тени от фонарей, фар и ламп', 'lighting'],
    mirror_quality: ['Качество зеркал', 'Отражения в зеркалах и стёклах', 'lighting'],
    particle_quality: ['Качество частиц', 'Дым, искры, брызги и взрывы', 'world'],
    reflection_quality: ['Качество отражений', 'Экранные и планарные отражения', 'lighting'],
    subsurface_scatter_quality: ['Подповерхностное рассеивание', 'Качество кожи персонажей (SSS)', 'lighting'],
    tessellation: ['Тесселяция', 'Геометрическая детализация поверхностей', 'world'],
    texture_quality: ['Качество текстур', 'Общий пресет разрешения текстур', 'textures'],
    volumetrics_quality: ['Объёмные эффекты (туман/облака)', 'Качество волюметрики атмосферы', 'lighting'],
    water_quality: ['Качество воды', 'Общий пресет рендера воды', 'textures'],
    async_compute_enabled: ['Async Compute движка', 'Использование compute-очереди игрой', 'picture'],
    alpha_transmission: ['Прозрачность листвы/стёкол', 'Качество alpha-transmission проходов', 'world'],
    bvh_quality: ['Качество BVH-структур', 'Детализация ускоряющей структуры сцены', 'lighting'],
    damage_models_enabled: ['Модели повреждений', 'Деформация кузовов транспорта', 'world'],
    decal_quality: ['Качество декалей', 'Следы шин, пулевые отверстия, грязь', 'world'],
    decoration_resolution_shift: ['Сдвиг разрешения декораций', 'Снижение разрешения мелкого декора', 'textures'],
    deepsurface_quality: ['Детализация грунта/песка', 'Следы на песке и грязи (DeepSurface)', 'world'],
    directional_screen_space_shadow_quality: ['Экранные тени солнца (SSSS)', 'Контактные тени в экранном пространстве', 'lighting'],
    fur_display_quality: ['Качество меха и шерсти', 'Детализация меха животных и одежды', 'world'],
    grass_lod: ['Дальность травы (Grass LOD)', 'Множитель отрисовки травы', 'world'],
    hair_gpu_memory_budget: ['Бюджет памяти волос', 'Выделение VRAM под симуляцию прядей', 'world'],
    hair_simulation_quality: ['Качество симуляции волос', 'Физика и тени волос персонажей', 'world'],
    lod_scale: ['Масштаб LOD (детализация)', 'Дистанция переключения моделей LOD', 'world'],
    tex_lod_scale_global: ['LOD текстур: глобальный', 'Общий масштаб стриминга текстур', 'textures'],
    tex_lod_scale_mat_high: ['LOD текстур: материалы High', 'Масштаб текстур высокого приоритета', 'textures'],
    tex_lod_scale_mat_med: ['LOD текстур: материалы Med', 'Масштаб текстур среднего приоритета', 'textures'],
    tex_lod_scale_mat_low: ['LOD текстур: материалы Low', 'Масштаб текстур низкого приоритета', 'textures'],
    tex_lod_scale_buildings: ['LOD текстур: здания', 'Дальность чётких текстур зданий', 'textures'],
    tex_lod_scale_objects: ['LOD текстур: объекты', 'Дальность чётких текстур пропов', 'textures'],
    tex_lod_scale_hd: ['LOD текстур: HD-модели', 'Порог переключения HD-текстур', 'textures'],
    tex_lod_scale_orphan_hd: ['LOD текстур: отдельные HD', 'Порог для одиночных HD-активов', 'textures'],
    tex_lod_scale_lod: ['LOD текстур: уровень LOD', 'Масштаб дальних LOD-текстур', 'textures'],
    tex_lod_scale_slod1: ['LOD текстур: SLOD 1', 'Масштаб супер-дальних текстур 1', 'textures'],
    tex_lod_scale_slod2: ['LOD текстур: SLOD 2', 'Масштаб супер-дальних текстур 2', 'textures'],
    tex_lod_scale_slod3: ['LOD текстур: SLOD 3', 'Масштаб супер-дальних текстур 3', 'textures'],
    tex_lod_scale_slod4: ['LOD текстур: SLOD 4', 'Масштаб супер-дальних текстур 4', 'textures'],
    small_cull_threshold: ['Отсечение мелких объектов', 'Чем выше значение, тем сильнее отсечение мелочи', 'world'],
    max_tex_upgrades_per_frame: ['Апгрейдов текстур за кадр', 'Лимит подгрузки текстур в одном кадре', 'textures'],
    texture_streaming_quality: ['Качество стриминга текстур', 'Скорость и агрессивность подгрузки', 'textures'],
    lens_flares_screen_res_div_exponent: ['Делитель бликов линз', 'Снижение разрешения эффекта бликов', 'picture'],
    ped_max_texture_quality: ['Макс. текстуры пешеходов', 'Потолок качества текстур NPC', 'textures'],
    ped_prop_max_texture_quality: ['Макс. текстуры аксессуаров', 'Очки, шляпы, сумки NPC', 'textures'],
    pom_quality: ['Parallax Occlusion Mapping', 'Объёмный рельеф асфальта и стен', 'world'],
    rt_directional_shadows: ['RT-тени солнца', 'Трассированные тени направленного света', 'lighting'],
    rt_local_shadows: ['RT-тени локальные', 'Трассированные тени от фонарей', 'lighting'],
    rt_lod_light_shadows: ['RT-тени дальних огней', 'Тени от LOD-источников света', 'lighting'],
    rt_dynamic_shadows: ['RT-динамические тени', 'Трассированные тени движущихся объектов', 'lighting'],
    shadow_alpha_shadow_quality: ['Тени прозрачных объектов', 'Качество теней листвы и сеток', 'lighting'],
    shadow_alpha_tinted_shadows: ['Цветные тени через стекло', 'Окрашивание теней прозрачными материалами', 'lighting'],
    shadow_grass_shadows: ['Тени травы', 'Затенение и отбрасывание теней травой', 'lighting'],
    shadow_long_shadows: ['Длинные тени', 'Удлинённые тени на закате и рассвете', 'lighting'],
    shadow_particle_shadows: ['Тени частиц', 'Тени от дыма и пыли', 'lighting'],
    shadow_soft_shadows: ['Мягкие тени', 'Фильтрация краёв теней', 'lighting'],
    sharpen_intensity: ['Интенсивность резкости движка', 'Встроенный фильтр резкости RAGE', 'picture'],
    ssro_sample_count: ['Сэмплы отражений (SSRO)', 'Число лучей экранных отражений', 'lighting'],
    transfer_queues_enabled: ['Очереди переноса (Transfer)', 'Использование Copy Queue движком', 'picture'],
    tree_quality: ['Качество деревьев', 'Детализация крон и стволов', 'world'],
    tree_tessellation_enabled: ['Тесселяция деревьев', 'Дополнительная геометрия коры', 'world'],
    imposter_quality: ['Качество импостеров', 'Спрайты очень дальних деревьев', 'world'],
    vehicle_lod_bias: ['Сдвиг LOD транспорта', 'Дальность детальных моделей машин', 'world'],
    vehicle_max_texture_quality: ['Макс. текстуры транспорта', 'Потолок качества текстур автомобилей', 'textures'],
    vehicle_hd_count: ['Лимит HD-машин в кадре', 'Сколько авто держатся в высоком LOD', 'world'],
    volumetrics_lighting_quality: ['Освещение тумана/облаков', 'Качество объёмного рассеивания света', 'lighting'],
    volumetrics_raymarch_resolution_unclamped: ['Безлимитный реймарчинг тумана', 'Не ограничивать разрешение лучей тумана', 'lighting'],
    water_lighting_quality: ['Освещение воды', 'Каустика и свет на поверхности воды', 'textures'],
    water_reflection_res_x: ['Отражения воды (ширина)', 'Горизонтальное разрешение отражений воды', 'textures'],
    water_reflection_res_y: ['Отражения воды (высота)', 'Вертикальное разрешение отражений воды', 'textures'],
    water_reflection_ssr: ['SSR-отражения воды', 'Экранные отражения на воде', 'textures'],
    water_simulation_quality: ['Физика волн воды', 'Качество симуляции течений и брызг', 'textures'],
    water_surface_wave_sim_quality: ['Поверхностные волны', 'Детализация мелкой ряби', 'textures'],
    water_tessellation_quality: ['Тесселяция воды', 'Геометрическая сетка поверхности воды', 'textures'],
    weapon_max_texture_quality: ['Макс. текстуры оружия', 'Потолок качества текстур оружия', 'textures'],
    world_height_shadow_quality: ['Тени карты высот мира', 'Глобальные тени от рельефа', 'lighting'],
    map_msaa: ['Сглаживание карты (MSAA)', 'MSAA миникарты и карты мира', 'picture'],
    vrs_enabled: ['Variable Rate Shading (VRS)', 'Переменная частота затенения', 'picture'],
    timecycle_quality: ['Качество времени суток', 'Атмосферные переходы и небо', 'lighting'],
    manual_mip_bias: ['Ручной MIP Bias', 'Сдвиг чёткости текстур (− резче / + мягче)', 'textures'],
  };

  const RU_VAL = {
    default: 'По умолчанию',
    off: 'Выкл',
    on: 'Вкл',
    low: 'Низкое',
    medium: 'Среднее',
    high: 'Высокое',
    ultra: 'Ультра',
    borderless: 'Без рамок',
    windowed: 'В окне',
    native: 'Нативное (100%)',
    'ultra quality': 'Ультра-качество (77%)',
    quality: 'Качество (67%)',
    balanced: 'Баланс (58%)',
    performance: 'Производительность (50%)',
    'ultra performance': 'Ультра-произв. (33%)',
    full: 'Полная',
    '1 level down': '−1 уровень',
    '2 levels down': '−2 уровня',
    near: 'Только близкие',
    all: 'Все',
    boost: 'Усиленный (Boost)',
    auto: 'Авто',
    mvfg: 'MVFG (Pascal 2x–3x)',
    fsr: 'AMD FSR',
    dlss: 'NVIDIA DLSS',
    xess: 'Intel XeSS',
    rcas: 'AMD RCAS',
    cas: 'AMD CAS',
    off: 'Выкл',
    light: 'Light (LARP_MESH_INDEXED=0)',
    'day / indoor': 'День / Интерьер',
    'night / contrast': 'Ночь / Контраст',
  };

  const RU_CTRL = {
    Enabled: ['Нативная клавиатура и мышь', 'Основной переключатель MNK-перехвата', 'bool'],
    NativeAim: ['Прямой 1:1 обзор мышью', 'Отключает эмуляцию стика для прицеливания', 'bool'],
    Sensitivity: ['Чувствительность стика', 'Скорость вращения камеры в режиме стика', 'text'],
    AimSensitivity: ['Чувствительность прицела (1:1)', 'Точность нативного обзора мышью', 'text'],
    InvertY: ['Инверсия оси Y', 'Инвертировать вертикальный обзор', 'bool'],
    MenuMouse: ['Курсор мыши в меню и карте', 'Наведение, клик и зум карты колёсиком', 'bool'],
    Prompts: ['Подсказки кнопок', 'Показывать клавиши ПК или геймпад', 'select', ['auto', 'keys', 'xbox', 'playstation']],
    AutoPadLayout: ['Авто-раскладка геймпада', 'Контекстная адаптация пешком / авто / воздух', 'bool'],
    LmbMelee: ['Удар на ЛКМ без оружия', 'Полноценное комбо ближнего боя кликом мыши', 'bool'],
    KeyboardDriving: ['Вождение с клавиатуры', 'Плавный руль и газ с WASD', 'bool'],
    VehicleAutoCenter: ['Автоцентр камеры в машине', 'Возврат камеры за машиной при езде', 'select', ['auto', 'on', 'off']],
    NativeActions: ['Нативные действия ПК', 'Отдельные клавиши для фар, гудка, радио и т.д.', 'bool'],
    WheelWeaponSwitch: ['Смена оружия колёсиком', 'Прокрутка колёсика листает слоты оружия', 'bool'],
    SprintMode: ['Режим бега', 'Удержание (holda), авто-тап (tap), клик LS (click) или удержание LS (hold)', 'select', ['holda', 'tap', 'click', 'hold']],
    MoveUp: ['Вперёд'], MoveDown: ['Назад'], MoveLeft: ['Влево'], MoveRight: ['Вправо'],
    Sprint: ['Бег (Спринт)'], Dive: ['Присесть / Уклонение'], QuickThrow: ['Быстрый бросок'],
    SwitchShoulder: ['Сменить плечо'], Focus: ['Спецспособность'],
    RightStickMouse: ['Правый стик мышью (мини-игры)'], LeftStickMouse: ['Левый стик мышью (мини-игры)'],
    Headlights: ['Фары'], Horn: ['Гудок'], VehicleRadio: ['Меню радио (в машине)'],
    CameraNext: ['Смена камеры (1 клавиша)'],
    Handbrake: ['Ручник'], VehicleAim: ['Прицел из авто'],
    AircraftYawLeft: ['Самолёт: рысканье влево'], AircraftYawRight: ['Самолёт: рысканье вправо'],
    AircraftPitchForward: ['Самолёт: нос вниз'], AircraftPitchBack: ['Самолёт: нос вверх'],
    AircraftRollLeft: ['Самолёт: крен влево'], AircraftRollRight: ['Самолёт: крен вправо'],
    AircraftGear: ['Шасси'],
    RT: ['Огонь / Газ (RT)'], LT: ['Прицел / Тормоз (LT)'],
    A: ['Подтвердить (A)'], B: ['Перезарядка / Назад (B)'],
    X: ['Прыжок (X)'], Y: ['Сесть в авто / Действие (Y)'],
    LB: ['Колесо оружия (LB)'], RB: ['Укрытие (RB)'],
    LS: ['Присесть / Стелс (LS)'], RS: ['Оглянуться (RS)'],
    Menu: ['Меню паузы'], View: ['Камера / Карта'],
    DpadUp: ['Телефон (Вверх)'], DpadDown: ['Персонажи (Вниз)'],
    DpadLeft: ['Крестовина влево'], DpadRight: ['Действие / Вправо'],
    LookUp: ['Взгляд вверх'], LookDown: ['Взгляд вниз'],
    LookLeft: ['Взгляд влево'], LookRight: ['Взгляд вправо'],
  };

  let state = {
    f10: [],
    bindings: [],
    engine: {},

    status: {},
    f10Cat: 'picture',
    sessionStart: Date.now(),
    rebindKey: null,
  };

  let toastTimer = null;
  function showToast(text) {
    const el = document.getElementById('toast');
    el.textContent = text;
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 2200);
  }

  function esc(str) {
    return String(str).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }

  // Frameless window drag & controls
  document.querySelector('.shell').addEventListener('mousedown', (e) => {
    if (e.button === 0 && e.target.closest('[data-drag]')) {
      invoke('window_drag').catch(() => {});
    }
  });
  document.getElementById('btn-min').addEventListener('click', () => invoke('window_minimize'));
  document.getElementById('btn-close').addEventListener('click', () => invoke('window_close'));

  // Main sidebar tabs
  const navTabs = [...document.querySelectorAll('.nav-item[role="tab"]')];
  const panels = [...document.querySelectorAll('.panel[role="tabpanel"]')];
  navTabs.forEach((tab) => {
    tab.addEventListener('click', () => {
      navTabs.forEach((t) => t.setAttribute('aria-selected', String(t === tab)));
      const target = tab.dataset.panel;
      panels.forEach((p) => { p.hidden = p.id !== target; });
      if (target === 'panel-logs') refreshLogs();
    });
  });

  // Open folder / link buttons
  document.addEventListener('click', (e) => {
    const btn = e.target.closest('[data-open]');
    if (!btn) return;
    invoke('open_path', { target: btn.dataset.open }).catch((err) => showToast(err.message));
  });

  // Launch / Stop / Check
  document.getElementById('btn-launch').addEventListener('click', async () => {
    const btn = document.getElementById('btn-launch');
    btn.disabled = true;
    try {
      if(!state.status?.attached){openProfile();return}
      const res = await invoke('launch_game');
      showToast('Запуск SandyPascal Studio…');
      await refreshStatus();
      if (res.close_on_launch) {
        setTimeout(() => invoke('window_close'), 1100);
      }
    } catch (err) {
      showToast(err.message);
    } finally {
      btn.disabled = !!(state.status?.game_running || state.status?.busy || state.status?.runtime_present===false );
    }
  });

  document.getElementById('btn-stop').addEventListener('click', async () => {
    try {
      if(!confirm('Закрыть игру? Несохранённый прогресс может быть потерян.'))return; await invoke('stop_game');
      showToast('Запрос закрытия отправлен');
      setTimeout(refreshStatus, 400);
    } catch (err) {
      showToast(err.message);
    }
  });

  let preparePoll = null;
  function stopPreparePoll() {
    if (preparePoll) { clearInterval(preparePoll); preparePoll = null; }
  }
  async function pollPrepareStatus() {
    try {
      const st = await invoke('prepare_status');
      const out = el('check-output');
      const lines = (st.lines || []).join('\n');
      if (out) {
        out.textContent = lines || st.summary || 'Выполняется прекомпиляция…';
        out.scrollTop = out.scrollHeight;
      }
      const cancelBtn = el('cancel-prepare');
      if (cancelBtn) cancelBtn.hidden = !st.running;
      if (!st.running) {
        stopPreparePoll();
        const btn = el('btn-prepare-shaders');
        if (btn) btn.disabled = false;
        if (st.ok === true) {
          showToast('Прекомпиляция шейдеров завершена');
          const banner = el('cache-v2-banner');
          if (banner) banner.hidden = true;
        }
        await refreshStatus();
      }
    } catch {
      stopPreparePoll();
    }
  }
  const prepBtn = document.getElementById('btn-prepare-shaders');
  if (prepBtn) {
    prepBtn.onclick = async () => {
      const mode = el('prepare-mode')?.value || 'balanced';
      el('tools').close();
      prepBtn.disabled = true;
      report('Оффлайн прекомпиляция шейдеров', 'Запуск оффлайн-прекомпиляции (' + mode + ')…', false, false);
      const cancelBtn = el('cancel-prepare');
      if (cancelBtn) cancelBtn.hidden = false;
      try {
        await invoke('prepare_shaders', { mode });
        stopPreparePoll();
        preparePoll = setInterval(pollPrepareStatus, 650);
        await pollPrepareStatus();
      } catch (err) {
        if (cancelBtn) cancelBtn.hidden = true;
        el('check-output').textContent = '[ОШИБКА]\n' + err.message;
        prepBtn.disabled = false;
      }
    };
  }
  const cancelPrepBtn = document.getElementById('cancel-prepare');
  if (cancelPrepBtn) {
    cancelPrepBtn.onclick = async () => {
      cancelPrepBtn.disabled = true;
      try {
        await invoke('cancel_prepare');
        showToast('Остановка прекомпиляции…');
        await pollPrepareStatus();
      } catch (e) {
        showToast(e.message);
      } finally {
        cancelPrepBtn.disabled = false;
      }
    };
  }

  document.getElementById('btn-check').addEventListener('click', async () => {
    el('tools').close();
    const out = document.getElementById('check-output');
    report('Проверить сборку','Проверка сборки…');
    try {
      const res = await invoke('run_check');
      out.textContent = (res.ok ? '[OK]\n' : '[ОШИБКА]\n') + res.output;
    } catch (err) {
      out.textContent = err.message;
    }
  });

  // Quick Home toggles

  document.getElementById('quick-close-launch').addEventListener('change', async (e) => {
    state.engine.close_on_launch = e.target.checked;
    await saveEngine();
  });

  // F10 subtabs & filters
  const f10Subtabs = [...document.querySelectorAll('#f10-subtabs .subtab')];
  f10Subtabs.forEach((t) => {
    t.addEventListener('click', () => {
      f10Subtabs.forEach((x) => x.setAttribute('aria-selected', String(x === t)));
      state.f10Cat = t.dataset.cat;
      renderF10();
    });
  });
  document.getElementById('f10-search').addEventListener('input', renderF10);
  document.getElementById('f10-only-changed').addEventListener('change', renderF10);

  function renderF10() {
    const query = document.getElementById('f10-search').value.trim().toLowerCase();
    const onlyChanged = document.getElementById('f10-only-changed').checked;
    const container = document.getElementById('f10-list');
    document.getElementById('f10-count').textContent = String(state.f10.length);
    document.querySelector('[data-cat=all]').textContent='Все ('+state.f10.length+')';

    const items = state.f10.filter((opt) => {
      const base=RU_F10[opt.key];
      const meta = document.documentElement.lang==='en' ? [opt.label||opt.key.replaceAll('_',' '),opt.comment||'',base?.[2]||opt.section] : base;
      const cat = meta ? meta[2] : (opt.section === 'picture' ? 'picture' : 'world');
      if (state.f10Cat !== 'all' && !query && cat !== state.f10Cat) return false;
      if (onlyChanged && opt.value === 'default') return false;
      if (query) {
        const title = (meta ? meta[0] : opt.key).toLowerCase();
        const desc = (meta ? meta[1] : opt.comment).toLowerCase();
        return opt.key.toLowerCase().includes(query) || title.includes(query) || desc.includes(query);
      }
      return true;
    });

    if (!items.length) {
      container.innerHTML = '<div class="card glass"><p class="row-desc">Ничего не найдено по текущему фильтру.</p></div>';
      return;
    }

    const card = document.createElement('div');
    card.className = 'card glass';
    const list = document.createElement('div');
    list.className = 'row-list';

    for (const opt of items) {
      const base=RU_F10[opt.key];
      const meta = document.documentElement.lang==='en' ? [opt.label||opt.key.replaceAll('_',' '),opt.comment||'',base?.[2]||opt.section] : base;
      const title = meta ? meta[0] : opt.key;
      const desc = meta ? meta[1] : (opt.comment || opt.key);
      const modified = opt.value !== 'default';

      const row = document.createElement('div');
      row.className = 'row-item';

      const textDiv = document.createElement('div');
      textDiv.className = 'row-text';
      textDiv.innerHTML = `
        <span class="row-title">
          ${esc(title)}
          <span class="tag-pill ${opt.live ? 'live' : ''}">${opt.live ? 'сразу' : 'перезапуск'}</span>
          ${modified ? '<span class="tag-pill modified">изменено</span>' : ''}
        </span>
        <span class="row-desc">${esc(desc)} <span style="opacity:.45">(${esc(opt.key)})</span></span>
      `;

      let control;
      if (opt.values && opt.values.length > 0) {
        control = document.createElement('select');
        control.className = 'sp-select';
        for (const v of opt.values) {
          const o = document.createElement('option');
          o.value = v;
          o.textContent = RU_VAL[v] || v;
          if (v === opt.value) o.selected = true;
          control.appendChild(o);
        }
        control.addEventListener('change', async () => {
          opt.value = control.value;
          try {
            state.f10=(await invoke('save_f10', { updates: { [opt.key]: opt.value } })).f10;
            showToast(`${title}: ${RU_VAL[opt.value] || opt.value}`);
            renderF10();
          } catch (err) {
            showToast(err.message);
          }
        });
      } else {
        control = document.createElement('input');
        control.type = 'text';
        control.className = 'text-input';
        control.value = opt.value;
        control.addEventListener('change', async () => {
          opt.value = control.value.trim() || 'default';
          try {
            state.f10=(await invoke('save_f10', { updates: { [opt.key]: opt.value } })).f10;
            showToast(`Сохранено: ${title}`);
          } catch (err) {
            showToast(err.message);
          }
        });
      }

      row.append(textDiv, control);
      list.appendChild(row);
    }

    card.appendChild(list);
    container.innerHTML = '';
    container.appendChild(card);
  }

  // Controls (F10 -> Controls / bindings-gtav.ini)
  function renderControls() {
    const container = document.getElementById('controls-list');
    container.innerHTML = '';
    const groups = [
      ['general', 'Основные параметры F10 → Controls'],
      ['onfoot', 'Передвижение и действия пешком'],
      ['vehicle', 'Транспорт и авиация'],
      ['gamepad', 'Сопоставление кнопок геймпада'],
    ];

    for (const [gid, gtitle] of groups) {
      const entries = state.bindings.filter((b) => b.group === gid);
      if (!entries.length) continue;

      const card = document.createElement('div');
      card.className = 'card glass';
      card.innerHTML = `<div class="card-head"><h2>${esc(gtitle)}</h2></div>`;
      const list = document.createElement('div');
      list.className = 'row-list';

      for (const entry of entries) {
        const meta = RU_CTRL[entry.key] || [entry.key, '', 'key'];
        const title = meta[0];
        const desc = meta[1] || entry.key;
        const kind = gid === 'general' ? (meta[2] || 'text') : 'key';

        const row = document.createElement('div');
        row.className = 'row-item';
        const textDiv = document.createElement('div');
        textDiv.className = 'row-text';
        textDiv.innerHTML = `<span class="row-title">${esc(title)}</span><span class="row-desc">${esc(desc)}</span>`;

        let ctrl;
        if (kind === 'bool') {
          ctrl = document.createElement('input');
          ctrl.type = 'checkbox';
          ctrl.className = 'ios-switch';
          ctrl.checked = entry.value === '1' || entry.value === 'on' || entry.value === 'true';
          ctrl.addEventListener('change', async () => {
            entry.value = ctrl.checked ? '1' : '0';
            await invoke('save_binding', { key: entry.key, value: entry.value });
            showToast(`${title}: ${ctrl.checked ? 'Вкл' : 'Выкл'}`);
          });
        } else if (kind === 'select') {
          ctrl = document.createElement('select');
          ctrl.className = 'sp-select';
          for (const v of meta[3] || []) {
            const o = document.createElement('option');
            o.value = v;
            o.textContent = RU_VAL[v] || v;
            if (v === entry.value) o.selected = true;
            ctrl.appendChild(o);
          }
          ctrl.addEventListener('change', async () => {
            entry.value = ctrl.value;
            await invoke('save_binding', { key: entry.key, value: entry.value });
            showToast(`${title}: ${RU_VAL[entry.value] || entry.value}`);
          });
        } else if (kind === 'text') {
          ctrl = document.createElement('input');
          ctrl.type = 'text';
          ctrl.className = 'text-input tabular';
          ctrl.value = entry.value;
          ctrl.addEventListener('change', async () => {
            entry.value = ctrl.value.trim();
            await invoke('save_binding', { key: entry.key, value: entry.value });
            showToast(`Сохранено: ${title}`);
          });
        } else {
          ctrl = document.createElement('button');
          ctrl.type = 'button';
          ctrl.className = 'key-btn';
          ctrl.textContent = entry.value;
          ctrl.addEventListener('click', () => startRebind(entry, title));
        }

        row.append(textDiv, ctrl);
        list.appendChild(row);
      }
      card.appendChild(list);
      container.appendChild(card);
    }
  }

  function startRebind(entry, title) {
    state.rebindKey = entry;
    document.getElementById('rebind-title').textContent = title;
    document.getElementById('rebind-modal').hidden = false;
  }

  function closeRebind() {
    state.rebindKey = null;
    document.getElementById('rebind-modal').hidden = true;
  }

  document.getElementById('rebind-cancel').addEventListener('click', closeRebind);

  function mapKeyName(e) {
    if (e.code === 'Escape') return null;
    if (e.code === 'Space') return 'Space';
    if (e.code === 'ShiftLeft' || e.code === 'ShiftRight') return 'Shift';
    if (e.code === 'ControlLeft' || e.code === 'ControlRight') return 'Ctrl';
    if (e.code === 'AltLeft' || e.code === 'AltRight') return 'Alt';
    if (e.code === 'CapsLock') return 'CapsLock';
    if (e.code === 'Tab') return 'Tab';
    if (e.code === 'Enter') return 'Enter';
    if (e.code === 'Backspace') return 'Backspace';
    if (e.code.startsWith('Arrow')) return e.code.slice(5);
    if (e.code.startsWith('Key')) return e.code.slice(3);
    if (e.code.startsWith('Digit')) return e.code.slice(5);
    return e.key.length === 1 ? e.key.toUpperCase() : e.code;
  }

  window.addEventListener('keydown', async (e) => {
    if (!state.rebindKey) return;
    e.preventDefault();
    const mapped = mapKeyName(e);
    if (!mapped) {
      closeRebind();
      return;
    }
    const entry = state.rebindKey;
    entry.value = mapped;
    closeRebind();
    await invoke('save_binding', { key: entry.key, value: mapped });
    renderControls();
    showToast(`Назначено: ${mapped}`);
  });

  document.getElementById('rebind-modal').addEventListener('mousedown', async (e) => {
    if (!state.rebindKey || e.target.closest('#rebind-cancel')) return;
    if (e.target.closest('.modal-card') && e.button === 0) return;
    e.preventDefault();
    const map = { 0: 'Mouse1', 2: 'Mouse2', 1: 'Mouse3', 3: 'Mouse4', 4: 'Mouse5' };
    const mapped = map[e.button];
    if (!mapped) return;
    const entry = state.rebindKey;
    entry.value = mapped;
    closeRebind();
    await invoke('save_binding', { key: entry.key, value: mapped });
    renderControls();
    showToast(`Назначено: ${mapped}`);
  });

  // Engine & Audio (SandyPascal)
  const ENGINE_GROUPS = [
    {
      title: 'Оптимизации GTX Pascal и CPU',
      items: [
        { k: 'heap_scatter', t: 'GPU Heap Scatter', d: 'Ускорение загрузки буферов', type: 'bool' },
        { k: 'tick_hold', t: 'Удержание игрового тика', d: 'Регулирует задержку перед игровым тиком. Для сравнения отключите и перезапустите игру.', type: 'bool' },
        { k: 'async_compute', t: 'Async Compute очередь', d: 'Параллельная очередь вычислений', type: 'bool' },
        { k: 'submit_ahead', t: 'Асинхронная отправка (Submit Ahead)', d: 'Упреждающая отправка командных списков', type: 'bool' },
        { k: 'defer_lists', t: 'Многопоточная трансляция (Defer Lists)', d: 'Распараллеливание списков на 8 потоков', type: 'bool' },
        { k: 'skip_shadow_mesh', t: 'Фильтр теней меш-шейдеров', d: 'Пропуск дальних каскадов теней для GTX Pascal', type: 'select', vals: ['close', 'far', 'off', 'all'] },
        { k: 'pipeline_precompile', t: 'Предкомпиляция шейдеров при старте', d: 'Auto подбирает режим для видеокарты. Full загружает всю историю, иногда более 100 000 вариантов. Lazy ускоряет старт.', type: 'select', vals: ['auto', 'full', 'lazy'] },
        { k: 'hang_workaround', t: 'Обход зависаний GPU (0x887A0006)', d: 'Light отключает LARP_MESH_INDEXED (помогает на части GTX 10xx при зависании устройства).', type: 'select', vals: ['off', 'light'] },
        { k: 'driver_cache_trim', t: 'Обрезка NVIDIA DXCache', d: 'Прогрев и очистка холодных страниц кэша драйвера', type: 'bool' },
      ],
    },
    {
      title: 'Звук и приоритеты потоков',
      items: [
        { k: 'audio_lock', t: 'Блокировка аудио-памяти (Audio Lock)', d: 'Удерживает буферы XMA в ОЗУ без сброса в файл подкачки', type: 'bool' },
        { k: 'disable_ecoqos', t: 'Отключить Windows EcoQoS', d: 'Запрещает Windows сбрасывать частоты аудио и рендера', type: 'bool' },
        { k: 'audio_buffer_ms', t: 'Буфер звука (мс)', d: 'Запас декодированных данных. Автоматический профиль использует 250 мс.', type: 'select', vals: [100, 120, 150, 180, 250, 320, 350, 500] },
        { k: 'title_priority_max', t: 'Потолок приоритета игры', d: 'Ограничивает потоки игры, чтобы звук не голодал', type: 'select', vals: [0, 1, 2] },
      ],
    },
    {
      title: 'Картинка SandyPascal и ввод',
      items: [
        { k: 'rain_fix', t: 'Фикс капель дождя (Rain Fix)', d: 'Включает коррекцию отрисовки дождя', type: 'bool' },
        { k: 'ambient_chroma_scrub', t: 'Подавление цветного шума (Chroma Scrub)', d: 'Чистит вспышки в отражениях на Pascal', type: 'bool' },
        { k: 'ambient', t: 'Базовая яркость Ambient', d: 'Мягкая подсветка тёмных теней без RTGI', type: 'select', vals: ['0.40', '0.50', '0.60', '0.70', '0.80'] },
      ],
    },
  ];

  async function saveEngine() {
    try {
      await invoke('save_engine', state.engine);
      showToast('Параметры движка сохранены');
    } catch (err) {
      showToast(err.message);
    }
  }

  function renderEngine() {
    const automatic = state.autoAudio || {};
    const container = document.getElementById('engine-list');
    container.innerHTML = '';
    for (const grp of ENGINE_GROUPS) {
      const card = document.createElement('div');
      card.className = 'card glass';
      card.innerHTML = `<div class="card-head"><h2>${esc(grp.title)}</h2></div>`;
      const list = document.createElement('div');
      list.className = 'row-list';

      for (const item of grp.items) {
        const row = document.createElement('div');
        row.className = 'row-item';
        const textDiv = document.createElement('div');
        textDiv.className = 'row-text';
        textDiv.innerHTML = `<span class="row-title">${esc(item.t)}</span><span class="row-desc">${esc(item.d)}</span>`;

        const fixed = Object.hasOwn(automatic, item.k);
        const raw = fixed ? automatic[item.k] : state.engine[item.k];
        const effective = item.k==='skip_shadow_mesh' && raw==='pascal' ? 'far' : raw;
        let ctrl;
        if (item.type === 'bool') {
          ctrl = document.createElement('input');
          ctrl.type = 'checkbox';
          ctrl.className = 'ios-switch';
          ctrl.checked = Boolean(effective);
          ctrl.addEventListener('change', () => {
            state.engine[item.k] = ctrl.checked;
            saveEngine();
          });
        } else {
          ctrl = document.createElement('select');
          ctrl.className = 'sp-select';
          const values = [...item.vals];
          const current = effective;
          if (fixed && !values.includes(current)) values.push(current);
          if (typeof current === 'number' && !values.includes(current)) values.push(current);
          for (const v of values) {
            const o = document.createElement('option');
            o.value = String(v);
            o.textContent = RU_VAL[String(v)] || String(v);
            if (String(effective) === String(v)) o.selected = true;
            ctrl.appendChild(o);
          }
          ctrl.addEventListener('change', () => {
            const sample = item.vals[0];
            state.engine[item.k] = typeof sample === 'number' ? Number(ctrl.value) : ctrl.value;
            saveEngine();
          });
        }
        if (fixed) {
          ctrl.disabled = true;
          ctrl.title = 'Чтобы изменить, выберите пользовательский профиль';
        }
        row.append(textDiv, ctrl);
        list.appendChild(row);
      }
      card.appendChild(list);
      container.appendChild(card);
    }
  }

  // Logs
  async function refreshLogs() {
    const box = document.getElementById('log-box');
    try {
      const res = await invoke('get_logs');
      if (res.status) applyStatus(res.status);
      box.innerHTML = (res.lines || []).map((line) => {
        const cls = line.includes(' ERROR ') ? 'log-err' : line.includes(' WARN ') ? 'log-warn' : line.includes('INFO') ? 'log-ok' : '';
        return `<div class="${cls}">${esc(line)}</div>`;
      }).join('');
      box.scrollTop = box.scrollHeight;
    } catch (err) {
      box.textContent = err.message;
    }
  }
  document.getElementById('btn-refresh-logs').addEventListener('click', refreshLogs);

  // Live Status Application
  function applyStatus(st) {
    const changedProfile=Boolean(state.status?.save?.cmd)!==Boolean(st.save?.cmd);
    state.status = st || {};
    if(state.ready && changedProfile && !st.game_running){
      invoke('get_bootstrap').then(data=>{
        state.f10=data.f10||[];
        state.bindings=data.bindings||[];
        renderF10();renderControls();
      }).catch(e=>showToast(e.message));
    }
    const running = Boolean(st.game_running);
    const busyLabel=st.starting?'Запуск игры…':'Другой сеанс';
    const stage=st.stage==='Нет игрока'||st.stage==='No player'||!st.stage?(st.total>st.done?'Подготовка шейдеров…':'Загрузка игры…'):st.stage;
    const missing=st.runtime_present===false?'Нет runtime':!st.attached?(st.search?.running?'Поиск игры…':st.search?.found?.length>1?'Выберите игру':'Укажите игру'):null;
    displaySearch(st);


    const dot = document.getElementById('header-dot');
    dot.className = 'dot ' + (running ? 'online' : '');
    document.getElementById('header-status-text').textContent = running
      ? (st.display_fps ? `В игре · ${Math.round(st.display_fps)} FPS` : 'Игра запущена')
      : missing || (!st.attached?'Подтвердите путь':'Готово');


    document.getElementById('m-stage').textContent = running ? stage : st.busy ? busyLabel : missing || (!st.attached?'Подтвердите путь':'Готово к запуску');
    const readyToPlay = st.attached && !st.busy && !missing;
    el('sun-status').classList.toggle('ok',!!readyToPlay || running);
    el('sun-indicator').textContent=running?'▶':readyToPlay?'✓':st.search?.running?'…':'!';
    el('btn-launch').hidden=running;
    el('btn-stop').hidden=!running;
    const save=st.save;
    const story=running && Number.isInteger(st.story_done) && st.story_total>0 && st.story_done>=0 && st.story_done<=st.story_total;
    const fps=st.display_fps || st.native_fps;
    el('m-fps').textContent=running && fps>0 ? String(Math.round(fps)) : '—';
    el('save-kind').textContent=running ? (story?'Сюжет '+st.story_done+' / '+st.story_total:'Текущий сеанс') :
      (save?.cmd?'Сохранение · CMD':'Сохранение');
    el('save-title').textContent=running ? (st.mission || st.location || st.character || stage) : (save?.title || 'Нет сохранений');
    const date=save?.date?new Date(save.date*1000).toLocaleString(document.documentElement.lang,{year:'numeric',month:'short',day:'numeric',hour:'2-digit',minute:'2-digit'}):'';
    el('scene-line').textContent=running ? [st.character,st.location,st.total>st.done?'PSO '+st.done+' / '+st.total:null].filter(x=>x && x!==el('save-title').textContent).join(' · ') :
        (date || 'После первого сохранения');
    el('story').hidden=!story;
    if(story){el('story').max=st.story_total;el('story').value=st.story_done}
    el('session-card').title=[el('save-title').textContent,el('scene-line').textContent,!running && save?.cmd?'Активный профиль CMD':''].filter(Boolean).join(' · ');
    el('m-stage').title=el('m-stage').textContent;
    live(st,busyLabel); document.getElementById('btn-launch').disabled = installing || running || !!st.busy || st.runtime_present===false;
    el('btn-launch-label').textContent=st.attached?'Играть':st.search?.running?'Выбрать файл…':'Подключить игру';
    el('btn-launch-label').classList.toggle('long',!st.attached);
    el('link-status').textContent=st.attached?'Папка подключена · Изменить':'Подключить папку игры';
    document.getElementById('btn-stop').disabled = !running;

  }

  async function refreshStatus() {
    try {
      const st = await invoke('get_status');
      const detected=st.attached && !state.status?.attached;
      applyStatus(st);
      if(detected && !el('profile').open && !modified) showPlatform(await invoke('platform'));
    } catch { /* ignore transient poll errors */ }
  }
  // Bootstrap
  async function boot() {
    try {
      const data = await invoke('get_bootstrap');
      state.f10 = data.f10 || [];
      state.bindings = data.bindings || [];
      state.engine = data.engine || {};
      if (data.version) {
        const vb = el('ver-badge');
        if (vb) vb.textContent = 'SP v' + data.version;
        const ud = el('update-desc');
        if (ud) ud.textContent = 'v' + data.version + ' · Проверить на GitHub';
      }
      const banner = el('cache-v2-banner');
      const dismissKey = 'sp_cache_banner_dismissed_' + (data.version || '2.0.0');
      let dismissed = false;
      try { dismissed = localStorage.getItem(dismissKey) === '1'; } catch {}
      if (banner) {
        banner.hidden = !(data.cache_needs_v2_rebuild && !dismissed);
        const runBtn = el('cache-v2-run');
        if (runBtn) runBtn.onclick = () => {
          el('tools').showModal();
          cacheStatus().catch(cacheError);
        };
        const disBtn = el('cache-v2-dismiss');
        if (disBtn) disBtn.onclick = () => {
          banner.hidden = true;
          try { localStorage.setItem(dismissKey, '1'); } catch {}
        };
      }
      document.getElementById('quick-close-launch').checked = Boolean(state.engine.close_on_launch);
      renderF10();
      renderControls();

      renderEngine();
      applyStatus(data.status || {});
      state.ready=true;
      setInterval(refreshStatus, 1500);
      if(data.update_error) report('Ошибка установки',data.update_error,true);
      setTimeout(() => checkForUpdates(true), 1200);
    } catch (err) {
      showToast('Ошибка загрузки: ' + err.message);
    }
  }


  const el=id=>document.getElementById(id),form=el('machine'),fields=form.elements;
  let updateInfo = null, installing = false;
  const updBtn = el('btn-update'), desc = el('update-desc'), act = el('update-action');
  const modal = el('report');
  function report(title, text, release=false, install=false) {
    el('report-title').textContent=title;
    el('check-output').textContent=text;
    el('release').hidden=!release;
    el('accept-update').hidden=!install;
    const cancelBtn = el('cancel-prepare');
    if (cancelBtn) cancelBtn.hidden = true;
    if(!modal.open) modal.showModal();
  }
  el('close-report').onclick=()=>modal.close();
  el('release').onclick=()=>invoke('open_release').catch(e=>{el('check-output').textContent=e.message});
  el('discord').onclick=()=>invoke('open_discord').catch(()=>showToast('discord.gg/47FNPnnfDa'));
  async function checkForUpdates(silent) {
    if(updBtn.disabled || (silent && updateInfo)) return;
    updBtn.disabled=true;
    desc.textContent='Проверяем GitHub Releases…';
    act.textContent='…';
    try {
      const info=await invoke('check_update');
      updateInfo=info;
      el('update-title').textContent=info.has_update?'Доступно обновление '+info.latest:'Обновления';
      desc.textContent='v'+info.current+(info.has_update?' · Подробнее':' · Актуальная версия');
      act.textContent=info.has_update?'↓':'✓';
      if(!silent) showToast(info.has_update?'Найдено обновление '+info.latest:'Установлена последняя версия');
    } catch(e) {
      updateInfo=null;
      el('update-title').textContent='Обновления';
      desc.textContent='Нет связи · Повторить проверку';
      act.textContent='↻';
      if(!silent) report('Ошибка проверки',e.message,true);
    } finally {updBtn.disabled=false}
  }
  updBtn.onclick=()=>{
    if(!updateInfo?.has_update) return checkForUpdates(false);
    const ok=/^sha256:[a-f0-9]{64}$/i.test(updateInfo.asset?.digest||'');
    const warning=ok?'Официальный релиз заменит локальные исправления Studio. Лаунчер перезапустится.':'Нет проверяемого ZIP. Откройте страницу релиза.';
    report('SandyPascal '+updateInfo.latest,warning+'\n\n'+(updateInfo.notes||'').slice(0,6000),true,ok);
  };
  el('accept-update').onclick=async()=>{
    if(installing || !updateInfo?.asset) return;
    if(state.status?.game_running || state.status?.busy) return report('Обновления','Сначала закройте игру.',true);
    modal.close();
    installing=true;
    updBtn.disabled=el('btn-launch').disabled=el('btn-close').disabled=el('btn-check').disabled=true;
    desc.textContent='Скачивание и проверка SHA-256…';
    act.textContent='…';
    try {
      const result=await invoke('install_update',{version:updateInfo.latest,digest:updateInfo.asset.digest});
      if(result.restart) return;
      showToast(result.message);
    } catch(e) {
      report('Ошибка установки',e.message,true);
    }
    installing=false;
    updateInfo=null;
    el('update-title').textContent='Обновления';
    desc.textContent='Повторить проверку';
    act.textContent='↻';
    updBtn.disabled=el('btn-close').disabled=el('btn-check').disabled=false;
    await refreshStatus();
  };
  const copyBtn = el('btn-copy-logs');
  if (copyBtn) {
    copyBtn.onclick = async () => {
      const txt = el('log-box')?.innerText || '';
      try {
        await navigator.clipboard.writeText(txt);
        showToast('Лог скопирован в буфер обмена');
      } catch {
        showToast('Не удалось скопировать лог');
      }
    };
  }
  const language=document.documentElement.dataset.language||'auto';
  for(const chooser of document.querySelectorAll('.language')){
    chooser.value=language;
    chooser.onchange=async()=>{
      try{await invoke('language',{mode:chooser.value});location.reload()}
      catch(e){chooser.value=language;showToast(e.message)}
    };
  }
  el('btn-max').onclick=()=>invoke('window_max');
  for(const v of ['Auto','Native','Emulated'])fields.cpu.add(new Option(v,v.toLowerCase()));
  for(const [label,val] of [['Auto','auto'],['Native','native'],['Emulated','emulated'],['Legacy (Wave64 / Old D3D12)','legacy']])fields.mesh.add(new Option(label,val));
  let modified=false;
  const openProfile=()=>{if(!el('profile').open)el('profile').showModal()};
  el('manage-game').onclick=openProfile;
  el('profile').addEventListener('close',()=>{modified=false});
  fields.game.oninput=()=>{modified=true};
  el('pick-game').onclick=async()=>{try{const path=await invoke('pick_game');if(path){fields.game.value=path;modified=true;el('game-result').textContent='Нажмите «Подтвердить», чтобы проверить выбранную папку.'}}catch(e){el('game-result').textContent=e.message}};
  el('system-card').onclick=openProfile;
  let cacheTimer;
  const cacheEn=()=>document.documentElement.lang==='en';
  async function cacheStatus(drives=true) {
    clearTimeout(cacheTimer);
    const st=await invoke('cache_status',{drives});
    if(drives) {
      el('cache-title').textContent=cacheEn()?'Cache drive':'Диск кэша';
      el('cache-path').textContent=st.path;
      const list=el('cache-drive');
      list.replaceChildren(new Option(cacheEn()?'Auto (original cache)':'Авто (исходный кэш)','auto'));
      for(const d of st.drives){
        const gb=(d.free/1073741824).toFixed(1);
        list.add(new Option(d.id+':  ·  '+(d.kind||'?')+'  ·  '+gb+' / '+(d.total/1073741824).toFixed(0)+' GiB'+(d.free<12884901888||d.kind==='HDD'?'  ⚠':''),d.id));
      }
      list.value=st.current==='auto'?'auto':st.current[0];
      if(list.selectedIndex<0)list.value='auto';
    }
    el('cache-status').textContent=st.message;
    el('cache-apply').textContent=cacheEn()?'Copy and switch':'Копировать и выбрать';
    for(const id of ['cache-drive','cache-apply','btn-prepare-shaders','btn-clear-dstorage'])el(id).disabled=st.busy;
    if(st.busy)cacheTimer=setTimeout(()=>cacheStatus(false).catch(cacheError),1000);
    else if(!drives)await cacheStatus(true);
  }
  function cacheError(e){el('cache-status').textContent=String(e);el('cache-apply').disabled=false;}
  el('cache-apply').onclick=async()=>{
    const drive=el('cache-drive').value;
    if(!confirm(drive==='auto'?(cacheEn()?'Return to the original cache?':'Вернуться к исходному кэшу?'):(cacheEn()?'Copy and verify the cache? The original will be kept. Do not close the launcher.':'Скопировать и проверить кэш? Исходная копия сохранится. Не закрывайте лаунчер.')))return;
    el('cache-apply').disabled=true;
    try {await invoke('cache_select',{drive});await cacheStatus(true);}catch(e){cacheError(e);}
  };
  el('btn-tools').onclick=()=>{el('tools').showModal();cacheStatus().catch(cacheError);};
  el('close-tools').onclick=()=>el('tools').close();
  el('tools-game').onclick=()=>{el('tools').close();openProfile()};
  const clearDsBtn=el('btn-clear-dstorage');
  if(clearDsBtn) clearDsBtn.onclick=async()=>{clearDsBtn.disabled=true;try{const r=await invoke('clear_dstorage');showToast(r.removed>0?'Кэш DirectStorage очищен':'Кэш DirectStorage уже пуст');}catch(e){showToast(e.message)}finally{clearDsBtn.disabled=false}};
  el('session-card').onclick=()=>{
    const s=state.status||{};
    if(s.game_running) return report('Текущий сеанс',[s.character,s.mission,s.location,el('save-kind').textContent,el('telemetry').textContent].filter(Boolean).join('\n'));
    report('Сохранение',[el('save-title').textContent,el('scene-line').textContent,s.save?.cmd?'При запуске будет использован профиль CMD с последним сохранением.':''].filter(Boolean).join('\n'));
  };
  el('dismiss').onclick=()=>el('profile').close();
  const nums=[];
  function live(st,busyLabel){
    const fmt=k=>Number.isFinite(st[k])?Number(st[k].toFixed(1)):'—';
    el('telemetry').textContent='FPS '+fmt('native_fps')+'  ·  с генерацией '+fmt('display_fps')+'  ·  1% low '+fmt('low')+'  ·  '+fmt('ms')+' мс\nCPU '+fmt('cpu')+'%  ·  GPU '+fmt('gpu')+'%  ·  RAM '+fmt('ram')+' МиБ  ·  VRAM '+fmt('vram')+' МиБ\nPSO '+(st.total?st.done+' / '+st.total:'—')+'  ·  Локация '+(st.location||'—');
    if(!st.game_running)nums.length=0;
    if(st.game_running && (st.display_fps||st.native_fps)>0)nums.push(st.display_fps||st.native_fps);if(nums.length>24)nums.shift();
    const canvas=el('spark'),ctx=canvas.getContext('2d');ctx.clearRect(0,0,100,32);
    if(nums.length>1){ctx.beginPath();ctx.strokeStyle='#97eb82';ctx.lineWidth=2;nums.forEach((n,i)=>ctx.lineTo(i*99/(nums.length-1),22-n*19/Math.max(...nums)));ctx.stroke()}
    if(st.busy)el('header-status-text').textContent=busyLabel;
  }
  function displaySearch(st){
    const hits=st.search?.found||[];
    if(!modified && st.game_present && (st.attached || !st.search?.running && hits.length===1))fields.game.value=st.game_path;
    el('profile-title').textContent=st.attached?'Оборудование и профиль':'Первый запуск · Подключите папку игры';
    el('save-machine').textContent=st.attached?'Сохранить для этого ПК':'Подтвердить и продолжить';
    el('telemetry').hidden=!st.game_running;
    el('setup-help').hidden=!!st.attached;
    const options=el('game-options');
    if(options.dataset.paths!==JSON.stringify(hits)){options.dataset.paths=JSON.stringify(hits);options.replaceChildren(...hits.map(p=>new Option(p,p)))}
    el('find-game').disabled=!!st.search?.running;
    if(modified && !st.search?.running)return;
    el('game-result').textContent=st.search?.running?'Идёт поиск · '+hits.length:hits.length>1?'Найдено '+hits.length+' · выберите путь в поле выше':st.attached?'Игра подключена':hits[0]||'Укажите путь вручную';
    if(st.game_present){fields.game.placeholder=st.game_path;fields.game.title=st.game_path}
    if(!st.search?.running && hits.length===1 && st.game_path!==hits[0])el('game-result').textContent='Найдено · '+hits[0];
  }
  el('find-game').onclick=async()=>{try{await invoke('search_game');await refreshStatus()}catch(e){el('game-result').textContent=e.message}};
  function showPlatform({config:c,hardware:h,plan:a,error,game}){
    fields.gpu.replaceChildren(new Option('Автовыбор','auto'));
    for(const g of h.gpus)fields.gpu.add(new Option(g.name+' · '+g.vram+' МиБ'+(g.supported?'':g.legacy?' · Legacy (Wave64)':' · несовместима'),g.id));
    for(const k of ['cpu','mesh','gpu','mode','game'])fields[k].value=c[k]||'';
    if(state.status?.attached)fields.game.value=state.status.game_path;
    if(state.status?.search)displaySearch(state.status);
    fields.game.placeholder=game||'Автопоиск на локальных дисках';
    const g=a?.gpu || h.gpus.find(x=>x.supported) || h.gpus[0];
    const gpu=(g?.name || '—').replace(/^(NVIDIA (GeForce )?|AMD (Radeon )?)/i,'');
    const cpu=(h.cpu || '—').replace(/\(R\)|\(TM\)|\bIntel\b|\bCPU\b| @.*/gi,'').replace(/\s+/g,' ').trim().replace(/(Xeon .*-\d+) 0$/i,'$1');
    el('gpu-name').textContent=gpu;
    el('gpu-name').title=g?.name || gpu;
    el('cpu-name').textContent=cpu;
    el('cpu-name').title=h.cpu || cpu;
    const engine=document.querySelector('#panel-engine .panel-sub');
    state.autoAudio = a && c.mode !== 'custom'
      ? {audio_buffer_ms:250, heap_scatter:false, async_compute:!!a.async_compute, submit_ahead:true,
         defer_lists:true, skip_shadow_mesh:'off', driver_cache_trim:!!a.driver_cache_trim,
         title_priority_max:a.title_priority_max, disable_ecoqos:true, ambient_chroma_scrub:true, ambient:'auto'}
      : a && (a.legacy || a.arc_safe) ? {async_compute:false} : null;
    if (state.engine) renderEngine();
    if (engine) engine.textContent = c.mode === 'custom'
      ? 'Ручные настройки применяются при следующем запуске.'
      : 'Параметры автоматического профиля заблокированы. Для их изменения выберите пользовательский профиль.';
    el('hardware').textContent=h.cpu+' · '+h.cores+' ядер / '+h.threads+' потоков · RAM '+h.ram+' МиБ · Windows '+h.os+'\n'+(g?g.name+' · '+g.arch+' · '+g.vram+' МиБ'+(g.bandwidth?' · '+Math.round(g.bandwidth/1000)+' ГБ/с':'')+(g.driver?' · '+g.driver:''):'—')+'\nИгра '+(h.storage[0]?.type||'—')+' · Кэш '+(h.storage[1]?.type||'—')+' · Экран '+h.width+'×'+h.height;
    const tune = a && a.scale !== "F10" ? (' · Subrender ' + (a.subrender || '—') + ' / Thin ' + (a.thin || '—') + ' · Async ' + (a.async_compute === false ? 'off' : 'on') + ' · HS=0') : '';
    el('resolved').textContent=error||('Профиль · CPU '+a.cpu+' · Mesh '+a.mesh+' · '+(a.scale==='F10'?'F10':a.resolution+' · '+a.scale+' ('+(a.scale_num||a.scale)+') · '+a.workers+' PSO')+tune+'\nВозможное ограничение · '+a.limit);
    el('mode-label').textContent=c.mode==='auto'?'Авто':fields.mode.selectedOptions[0]?.text||'—';
  }
  form.onsubmit=async e=>{e.preventDefault();try{showPlatform(await invoke('profile',Object.fromEntries(new FormData(form))));modified=false;await refreshStatus();el('profile').close();showToast('Игра подключена · Профиль сохранён')}catch(e){el('resolved').textContent=e.message;el('resolved').scrollIntoView({block:'nearest'})}};

  const paths={
   screen:'M3 3H21Q22 3 22 4V16H2V4Q2 3 3 3 M12 16V21M7 21H17',
   gpu:'M2 5H22V18H2ZM5 18V20H14V18M18 18V20M1 3V19 M18 11.5A4 4 0 1 1 10 11.5A4 4 0 1 1 18 11.5M5 9H7M5 13H7',
   download:'M12 2V15M6 9L12 15L18 9M3 15V21H21V15',
   chip:'M5 5H19V19H5Z M9 9H15V15H9Z M9 2V5M15 2V5M9 19V22M15 19V22M2 9H5M2 15H5M19 9H22M19 15H22',
   ram:'M2 6H22V17H2Z M6 10V13 M10 10V13 M14 10V13 M18 10V13 M5 17V20M10 17V20M15 17V20M20 17V20',
   home:'M2 11L12 3L22 11M5 9V21H10V14H14V21H19V9',
   layers:'M2 7L12 2L22 7L12 12Z M2 12L12 17L22 12M2 17L12 22L22 17',
   user:'M16 7A4 4 0 1 1 8 7A4 4 0 1 1 16 7M4 21V19Q4 14 12 14T20 19V21',
   flag:'M4 22V3Q9 0 13 3T21 3V14Q17 17 13 14T4 14',
   dial:'M4 19A10 10 0 1 1 20 19M11 15L17 8M12 4V6M5 8L7 10M19 8L18 9',
   stop:'M5 4H19Q21 4 21 6V18Q21 20 19 20H5Q3 20 3 18V6Q3 4 5 4Z',
   refresh:'M21 11A9 9 0 0 0 5 6L3 9M3 3V9H9M3 13A9 9 0 0 0 19 18L21 15M21 21V15H15',
   flash:'M14 2L4 14H11L10 22L20 10H13Z',
   folder:'M2 6Q2 3 5 3H10L13 6H20Q22 6 22 9V18Q22 21 19 21H5Q2 21 2 18ZM3 10H21',
   bookmark:'M5 21V4Q5 2 7 2H17Q19 2 19 4V21L12 16Z',
   pad:'M6 6Q3 6 2 16T8 17H16Q23 24 22 16T18 6ZM6 11H10M8 9V13M15 12H15.5M18 10H18.5',
   power:'M12 2V12M7 5A9 9 0 1 0 17 5',
   audio:'M2 11V14M7 6V18M12 2V22M17 6V18M22 10V14',
   file:'M5 2H14L20 8V22H5ZM14 2V8H20M9 12H16M9 16H16',
   gear:'M8 4L12 2L16 4L20 5L21 9L19 12L21 16L18 20L14 19L12 22L8 20L5 20L3 15L5 12L3 8L5 5ZM16 12A4 4 0 1 1 8 12A4 4 0 1 1 16 12'
  };
  function icons(selector,names){document.querySelectorAll(selector).forEach((e,i)=>{if(!names[i])return;e.querySelector('svg')?.remove();e.insertAdjacentHTML('afterbegin','<svg aria-hidden="true" width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round"><path d="'+paths[names[i]]+'"/></svg>')})}
  icons('.metric',['layers','user','flag','dial']); icons('.nav-item',['home',null,'pad','audio','file']);
  icons('#system-card strong',['screen']); icons('.component',['gpu','chip']); icons('.side-row',['gear','user']);icons('#btn-update',['download']);
  icons('.shortcut-grid button',['folder','bookmark','gear','folder']);icons('#btn-stop',['stop']);

  // A hidden WebView can suspend animation frames. Use load + layout, not rAF.
  const loaded=new Promise(resolve=>{
    if(document.readyState==='complete')resolve();
    else window.addEventListener('load',resolve,{once:true});
  });
  Promise.allSettled([loaded,boot()]).then(()=>{
    document.querySelector('.shell').getBoundingClientRect();
    invoke('ui_ready').catch(()=>{});
  });
  invoke('platform').then(showPlatform).catch(e=>{el('hardware').textContent=e.message;openProfile()});
})();


