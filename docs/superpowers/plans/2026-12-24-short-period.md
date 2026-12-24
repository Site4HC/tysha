# Короткий період Windows на виході. План реалізації

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** звук іде в CABLE Input порціями по 2,7 мс замість 10, і шлях від мікрофона до CABLE Output коротшає приблизно на 34 мс. Де Windows так не вміє, усе працює, як зараз.

**Architecture:** Міняється лише вихід. Новий модуль відкриває CABLE Input бібліотекою `wasapi` з коротким періодом у власному потоці й кличе той самий `CableReader`. Не вийшло: беремо теперішній потік cpal. Мікрофон, потік обробки, регулятор і наглядач лишаються ті самі.

**Tech Stack:** Rust, wasapi 0.28.0 (MIT, нова), cpal 0.18.2, ringbuf, rubato, windows-sys (вже є).

**Spec:** `CLAUDE.md`, `docs/decisions/0004-audio-priority.md`, `docs/decisions/0005-latency.md`, рішення Романа від 24.12.2026.

**Коли:** окрема гілка `short-period` і окремий PR, після злиття PR 4 і перед етапом 3. До підтвердження цього плану коду не пишемо.

## Global Constraints

- Повна затримка з нейромережею від мікрофона до CABLE Output: межа 130 мс, ціль 100 мс. Без нейромережі це відповідно 100 і 70 мс.
- Ексклюзивний режим не робимо. Налаштувань Windows і VB-Cable не міняємо, програма працює зі стандартними.
- Запас 20 мс не зменшуємо (див. «Що вже перевірено»).
- У потоці виходу після старту: без алокацій, м'ютексів, логів і нейромережі. Пріоритет MMCSS через наявний `AudioPriority`.
- Власний код без `unsafe`, єдиний виняток лишається `src/audio/priority.rs`.
- Пристрій відкриваємо лише за ID. «CABLE Output» ніколи не мікрофон.
- `deep_filter`, `tract-*`, `ndarray` не чіпати, `cargo update` не запускати. Наявні версії в `Cargo.lock` не змінюються.
- Перед комітом: `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`; `cargo test`; `cargo build --release`. Під час замірів на ПК нічого не компілювати.

## Що вже перевірено 24.12.2026

Чорновими програмами поза репозиторієм, на ПК Романа.

| Питання | Результат |
|---|---|
| Чи вміє CABLE Input короткий період | так: 128-480 кадрів, крок 1. Без прав адміністратора |
| Скільки це дає | клацання від нас до програми, яка слухає: 105 -> 71 мс |
| Чи встигаємо | 30 с на вільному й 30 с на повністю зайнятому ПК: найдовша пауза 3,8 мс, буфер (5,8 мс) жодного разу не спорожнів |
| Чи вміє `wasapi` | так: `get_shared_mode_engine_period`, `initialize_shared_audio_stream`. Перетворення формату тут немає, тому формат має збігатися з форматом кабелю |
| Чи дозволить менший запас | **ні**, див. нижче |
| Чи варто робити те саме для мікрофона | **поки ні**, див. нижче |

**Запас.** Симуляція на копії справжнього `pipeline.rs`: по 6 стартів на 10 хв, годинники різняться на 100 ppm, виклики запізнюються до 3 мс. Обриви за один старт:

| Періоди | 20 мс | 17 мс | 15 мс | 12 мс |
|---|---|---|---|---|
| мікрофон 10, вихід 10 (зараз) | 0 | 0 | 0 | 231-354 |
| мікрофон 10, вихід 2,7 (цей план) | **0** | 22-60 | 26-175 | 133-268 |
| мікрофон 2, вихід 2,7 | 0 | 0 | 87-316 | 1934-1974 |

На справжньому ПК 15 мс рветься вже зараз, хоча симуляція цього не показує: насправді паузи бувають довшими за 3 мс. Тому лишаємо 20.

Симуляцію зроблено до виправлення стрибків `waiting` (ADR-0003), тому в задачі 2 її треба повторити.

**Мікрофон.** Короткий період працює в обох: Realtek віддає звук за 2,4 мс замість 11, L80PRO за 2 замість 10. Але весь шлях став би коротшим лише приблизно на 4 мс, бо кадр 10 мс для моделі збирати однаково треба. Ще до 3 мс міг би дати менший запас. Ризик при цьому більший: у Realtek весь буфер лише 2,9 мс, а паузи доходили до 3,1; L80PRO за 40 с один раз загубив звук. Повертаємось до цього, лише якщо після виходу й нової моделі до цілі 100 мс бракуватиме кількох мілісекунд.

**Чесна оцінка.** 161 - 34 = 127 мс за межі 130. Це впритул: розкид між запусками до 12 мс, тож частина запусків може перевищити межу. До цілі 100 мс доведе лише модель без погляду вперед (етап 3, ще -20 мс).

## Рішення, які підтверджує Роман

1. **Період 128 кадрів (2,7 мс)**, найменший для кабелю. Якщо в замірах з'являться обриви, пробуємо 240 (5 мс) і показуємо обидва.
2. **Запас 20 мс і мікрофон не чіпаємо.**
3. **Параметр `--cable-buffer` прибираємо:** заміри показали, що він нічого не дає. Замість нього `--cable-period short|normal`, за замовчуванням `short`.

## Review Focus

- CABLE Input налаштовано на 44,1 кГц чи інше число каналів: короткий режим не відкриється, звук має піти звичайним. Тест у задачі 3.
- Короткий режим відкрився, але Windows перестала кликати: сторож перевідкриває за 2 с, як і зараз. Тест у задачі 4.
- Кабель перевстановили чи вимкнули під час роботи: стан `waiting`, потім звук повертається. Тест у задачі 4, перевірка на ПК.
- Відмовили в MMCSS: попередження, звук іде. На короткому періоді без пріоритету ризик обривів більший. Тест у задачі 3.
- Програма, яка слухає кабель, працює зі звичайним періодом 10 мс: їй нічого не заважає. Перевірка на ПК, Discord.

## Файли

| Файл | Навіщо | Задача |
|---|---|---|
| `scripts/latency.ps1` | однакові заміри до і після | 1 |
| `tests/pipeline.rs`, `src/audio/pipeline.rs` | читання порціями по 128 | 2 |
| `src/audio/cable.rs` | вихід через `wasapi`, вибір періоду | 3 |
| `src/audio/engine.rs`, `src/bin/tysha-cli.rs` | короткий або звичайний вихід, стан, параметр | 4 |
| `docs/decisions/0006-short-period.md` і решта документів | рішення й цифри | 5, 6 |

---

### Task 1: Гілка й заміри до змін

**Files:** Create: `scripts/latency.ps1`

- [ ] **Step 1:** після злиття PR 4: `git switch main`, `git pull`, `git switch -c short-period`; коміт `docs: update short period plan`, push, чернетка PR `Short Windows period for CABLE Input`.
- [ ] **Step 2:** `scripts/latency.ps1 -Mic realtek -Restarts 5 [-Busy] [-Options '...']`: запускає `tysha-cli latency` потрібну кількість разів, з `-Busy` займає всі ядра власними процесами PowerShell і прибирає їх наприкінці. Друкує таблицю: кожен запуск і медіана (мікрофон, буфери, ресемплер, Windows + VB-Cable, до CABLE Output, з нейромережею), `underruns`, `dropped`, `overflows`, `xruns`, `holes`. Коміт `test: add latency script`.
- [ ] **Step 3:** заміри «до»: Realtek і L80PRO, по 5 перезапусків, вільний і зайнятий ПК; `latency --cable` 5 разів; 15 хв `run` для обох мікрофонів. Sonar закрито. Зберегти вивід для задачі 5.

### Task 2: Pipeline з короткими порціями (TDD)

**Files:** Modify: `tests/pipeline.rs`, за потреби `src/audio/pipeline.rs`

**Interfaces:** Consumes: `connect`, `CableReader::read(&mut [f32], now: Instant)`, `Pipeline::step(now: Instant)`, `Stats`. Produces: нове поле `Setup::cable_period_ms: f64` (10,0 для звичайного режиму). Регулятор віднімає час від останнього виклику кабелю мінус пів періоду; зараз там зашито 10 мс, і з періодом 2,7 мс справжній запас став би на 3,7 мс меншим.

- [ ] **Step 1:** у `Simulation` додати `cable_frames: usize` (зараз зашито 480) і запізнення виклику кабелю `cable_jitter_ms`. Час рахувати в наносекундах: 128 кадрів це не ціле число мс.
- [ ] **Step 2:** тести з `cable_frames = 128` і `cable_jitter_ms = 1.0`:
  - `an_hour_with_short_cable_periods` для +100 і -100 ppm: після першої хвилини 0 обривів, запас 20 ±5 мс, немає клацань;
  - `every_start_phase_works_with_short_periods`: 40 стартів по 2 хв, перша порція мікрофона зсунута на 0-10 мс із кроком 0,25: 0 обривів після перших 5 с;
  - `average_waiting_does_not_depend_on_the_period`: 480 і 128 кадрів, справжній середній запас у буферах 20 ±1 мс в обох;
  - `long_stall_recovers_with_short_periods`: 300 мс зупинки, за 1 с запас знову 20 ±5 мс;
  - `period_changes_while_running`: 128 -> 480 -> 128 через новий `connect` з тими самими `Stats`.
- [ ] **Step 3:** тест проходить одразу: довести, що він уміє падати, запустивши його із запасом 12 мс. Тест падає: виправити `CableReader`, умови не послаблювати.
- [ ] **Step 4:** коміт `test: cover short cable periods`.

### Task 3: Вихід через wasapi (TDD)

**Files:** Create: `src/audio/cable.rs`. Modify: `src/audio/mod.rs`, `Cargo.toml`, `Cargo.lock`

**Interfaces:** Consumes: `CableReader`, `Stats`, `PauseMeter`, `AudioPriority`, `raise_priority` (перенести з `engine.rs` у `priority.rs`). Produces:

```rust
/// What the engine of Windows allows for a device, in frames.
pub struct PeriodRange { pub min: u32, pub max: u32, pub step: u32 }

/// The shortest period that is worth it. `None` if there is nothing shorter than normal.
pub fn pick_period(range: PeriodRange, format: Format, is_f32: bool) -> Option<u32>;

/// Plays until it is dropped. Tells about problems through `problems`.
pub struct ShortCable { pub period_ms: f32, /* stop flag and thread */ }

/// Gives `reader` back together with the reason if the short period does not work here.
pub fn open_short(device: &DeviceInfo, reader: CableReader, stats: Arc<Stats>, problems: Sender<String>)
    -> Result<ShortCable, (CableReader, anyhow::Error)>;
```

- [ ] **Step 1:** `cargo add wasapi@0.28.0`; `cargo deny --locked check advisories licenses` проходить, старі версії в `Cargo.lock` на місці. Нова ліцензія: зупинитися й спитати.
- [ ] **Step 2:** тести `pick_period`, спершу падають:

| min | max | step | формат | f32 | очікую |
|---|---|---|---|---|---|
| 128 | 480 | 1 | 48 кГц | так | `Some(128)` |
| 64 | 480 | 32 | 48 кГц | так | `Some(128)` |
| 96 | 480 | 50 | 48 кГц | так | `Some(150)` |
| 480 | 480 | 480 | 48 кГц | так | `None` |
| 128 | 480 | 1 | 44,1 кГц | так | `None` |
| 128 | 480 | 1 | 48 кГц | ні | `None` |
| 128 | 480 | 0 | 48 кГц | так | `None` (драйвер відповів нісенітницю) |

- [ ] **Step 3:** `open_short`. Об'єкти WASAPI живуть лише у своєму потоці `tysha-cable`, тому порядок такий: потік робить `initialize_mta`, знаходить пристрій через `DeviceEnumerator::get_device` (ID без префікса `wasapi:`), читає `get_mixformat` і `get_shared_mode_engine_period`, викликає `initialize_shared_audio_stream(.., TimingMode::Events, period)` і відповідає через канал, вийшло чи ні. **Лише після успіху** отримує `CableReader` другим каналом. Тому в разі невдачі `CableReader` лишається у викликача.
- [ ] **Step 4:** цикл потоку: `AudioPriority` і всі буфери до старту; чекати подію до 100 мс; `get_available_space_in_frames`; `PauseMeter::call`; `CableReader::read` у готовий `Vec<f32>`; перекласти в готовий `Vec<u8>` через `to_le_bytes`; `write_to_device`. Помилка: повідомити в `problems` і завершитись. `Drop`: прапорець зупинки, `stop_stream`, дочекатися потоку.
- [ ] **Step 5:** тест `unknown_device_gives_the_reader_back`: неіснуючий ID, `Err` за 5 с, повернутий `CableReader` і далі читає звук. Працює й на CI, де звукових карт немає.
- [ ] **Step 6:** коміт `feat: play into the cable with a short Windows period`.

### Task 4: Engine, повернення до звичайного режиму, перепідключення (TDD)

**Files:** Modify: `src/audio/engine.rs`, `src/bin/tysha-cli.rs`, `tests/cli.rs`

**Interfaces:** Consumes: `open_short`. Produces:

```rust
pub enum CablePeriod { Short, Normal }                 // EngineOptions.cable_period, Short by default
enum CableStream { Short(ShortCable), Normal(Stream) } // inside Session
// State::Running gets `cable_period_ms: f32`
/// `C` is `CableStream`, in tests anything. Also returns why it is not short.
fn short_or_normal<R, C>(wanted: CablePeriod, reader: R,
    short: impl FnOnce(R) -> Result<C, (R, anyhow::Error)>,
    normal: impl FnOnce(R) -> Result<C>) -> Result<(C, Option<String>)>;
```

- [ ] **Step 1:** тести, спершу падають:
  - `short_period_is_tried_first`; `normal_is_used_if_short_fails` (той самий `reader`, причина збережена); `normal_was_asked_for` (короткий навіть не пробуємо); `both_fail` (помилка звичайного режиму);
  - `every_reopening_tries_short_again` і `silent_short_cable_is_reopened` на наявному `FakeBackend`;
  - CLI: `--cable-period short`, `normal`, погане значення дає `Usage:`; `--cable-buffer` більше немає.
- [ ] **Step 2:** реалізувати. Причину повернення до звичайного режиму писати в лог один раз на сеанс: `CABLE Input works with the normal period: <причина>`. У рядку стану: `microphone: ..., CABLE Input every 2.7 ms`.
- [ ] **Step 3:** порядок закриття сеансу: мікрофон, вихід, потік обробки. Тест на наявний сценарій паніки потоку обробки лишається зеленим.
- [ ] **Step 4:** 60 с із L80PRO і 60 с із Realtek у режимах `short` і `normal`: звук є на CABLE Output, `holes` 0, пауза кабелю близько 2,7 і 10 мс. Коміт `feat: use the short period when the cable supports it`.

### Task 5: Заміри після змін

- [ ] **Step 1:** той самий `scripts/latency.ps1`, що в задачі 1. `short` і `normal` чергувати, а не запускати одночасно: короткий період діє на весь пристрій, тож вони вплинули б один на одного.
- [ ] **Step 2:** 15 хв `run` для обох мікрофонів, потім окремо 5 хв із повністю зайнятим процесором.
- [ ] **Step 3:** процесор і пам'ять у режимах `short` і `normal`, `scripts/measure.ps1`.
- [ ] **Step 4:** приймаємо `short` за замовчуванням, лише якщо все разом:
  - медіана Realtek до CABLE Output не більша за 100 мс, тобто з нейромережею не більша за 130;
  - `underruns`, `dropped` і `overflows`, які не збігаються з `xruns`, не частіші, ніж у `normal`;
  - `holes` не частіші, ніж у `normal`.

  Не виходить: спробувати 240 кадрів. Не виходить і так: зупинитися й показати Роману цифри. Умови самому не міняти.
- [ ] **Step 5:** незалежна перевірка коду всієї гілки, виправлення через тести.

### Task 6: Документи

- [ ] **Step 1:** `docs/decisions/0006-short-period.md`: контекст, рішення, альтернативи (ексклюзивний режим, короткий мікрофон, менший запас), таблиця до і після. Оновити `docs/known-issues.md`, `docs/diagrams/audio-path.md`, `CLAUDE.md` (стек, структура, факти, команди), конспект.
- [ ] **Step 2:** усі перевірки, CI зелений. Коміт `docs: record the short period`. PR показати Роману, злиття лише за його командою.

## Перевірки Романа для цього PR

- [ ] L80PRO у Discord, 10 хвилин: без тріску, `underruns` 0.
- [ ] Realtek у Discord, 2 хвилини.
- [ ] Адаптер витягнути на 10 с і вставити: голос повертається.
- [ ] Гра або відео у фоні, 10 хвилин.
- [ ] Discord закрити й відкрити, поки Тиша працює: голос повертається.
