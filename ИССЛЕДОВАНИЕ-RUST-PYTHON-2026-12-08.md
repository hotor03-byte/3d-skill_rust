# Rust, Python и 3D/нейросети — исследование 2026-12-08

## Метод и объём

Четыре независимых исследовательских потока:

1. производительность Rust и факторы сборки;
2. взаимодействие Rust ↔ Python;
3. Rust для машинного обучения и нейросетей;
4. Rust-экосистема для геометрии и мешей.

Открыто и проанализировано **107 источников**. После дедупликации по URL
(сняты `http/https`, `www`, завершающий слэш и фрагмент) осталось **104 уникальных
источника** — полный реестр в приложении. Три пересечения:

* `docs.rs/rayon` — R1-S16 и R3-S21;
* `ohadravid.github.io/.../rusty-python` — R2-S13 и R4-S9;
* `pyo3.rs/main/parallelism.html` — R3-S18 и R4-S4.

Поисковые сниппеты в счёт не шли. Четыре URL с ошибками 404/429 исключены.
Там, где источник — бенчмарк автора проекта или вендора, это отмечено: такие числа
используются как ориентир порядка величин, а не как нейтральное доказательство.

## Короткий ответ

**Единого множителя «Rust против Python» нет.** Он меняется от проигрыша до
десятков раз в зависимости от задачи, профиля сборки, наличия BLAS/GPU-ядер и
алгоритма.

| Задача | Честный ориентир | Почему |
|---|---|---|
| CPU-bound код без нативных зависимостей | обычно выигрыш Rust, часто разы | нет интерпретатора, компактные данные, SIMD |
| Плотная линейная алгебра на CPU | паритет или проигрыш | NumPy уже вызывает MKL/OpenBLAS |
| GPU-инференс через общий C/C++-бэкенд | **1.0×** | оба языка вызывают один и тот же libtorch/ORT/ggml |
| Нативный Rust-движок против C++-движка | 1.1–1.3× decode, 1.25–2.8× prefill | конкретная пара движков, не свойство языка |
| Rust-инференс против vLLM/PyTorch | от 1.33× до **0.075×** | зрелость GPU-ядер и батчинг |
| Обучение нейросетей | **0.07–0.1×** к настроенному PyTorch | незрелые автодиф/ядра/инструменты |
| Python-обвязка, токенизация, старт модели | 4–15× | именно CPU-bound обвязка, не GPU-математика |
| Наш замер на реальных 3MF | load 5–7×, prepare 8–11×, topology 13–14× | см. `geo-engine/BENCH-2026-12-08.md` |

Практический вывод для этого проекта: **Python — для исследований, обучения и
оркестрации; Rust — для горячих циклов, предсказуемого деплоя и CPU-bound работы.**
Для 3D-печати это сочетание особенно естественно.

---

## 1. Производительность Rust: что подтверждается

### 1.1 Release против debug — один из самых больших множителей

Rust Performance Book приводит **10–100×** между dev и release [R2-S1]. В кейсе
PyO3 ускорение после перехода на release составило **26×** [R4-S9]. Поэтому любой
бенчмарк без указания профиля сборки, LTO, `codegen-units` и `target-cpu`
неинтерпретируем.

Тот же источник даёт ориентиры: LTO **+10–20%**, PGO **+10%**, отдельно обсуждается
`codegen-units=1`; fat LTO прямо помечен как «not always faster» [R2-S1]. Это
совпадает с нашим опытом: `lto="thin"` + `codegen-units=1` ухудшил топологию
geo-engine с 890 до 1250 мс на 980k треугольников, поэтому в `Cargo.toml` это
намеренно выключено.

### 1.2 BLAS важнее языка

Наиболее показательный замер: NumPy **0.078 с**, наивный Rust **3.040 с**, Rust
`ndarray` **0.091 с** [R2-S2, R2-S10]. Rust выигрывает не потому, что «Rust», а
потому, что использует зрелую библиотеку линейной алгебры. Если Python-код уже
сводится к BLAS, переписывание на Rust без смены алгоритма не даст выигрыша.

Следствие для геометрии: нельзя сравнивать «Python» и «Rust», если Python вызывает
NumPy/SciPy/skimage с нативными ядрами, а Rust считает те же операции наивным
циклом. Нужно сравнивать алгоритмы и стек целиком.

### 1.3 Параллелизм не линейный

Бенчмарк Rayon показывает лучший случай около **1.318×**; на 14 потоках результат
может быть хуже, чем на 8, а на малых объёмах — хуже последовательного варианта
[R2-S12]. Это важная поправка к формуле «20 ядер = 20×»: наша машина имеет
20 логических ядер, но `topology` и `prepare` ускоряются не в 20 раз.

### 1.4 Rust не гарантирует победу над C++ или над хорошей Python-библиотекой

* Benchmarks Game: Rust проигрывает C++ в **6 из 10** сравнений [R2-S15]. Ожидать
  «Rust в два раза быстрее C++» нельзя.
* `orjson` быстрее `serde_json`, Python `hashlib` быстрее Rust-крейта `sha256`,
  Serde Untyped примерно равен CPython UltraJSON [R2-S8, R2-S10, R2-S20].
  «Библиотека написана на Rust» не равно «библиотека быстрая».
* Вендорский mesh-boolean бенчмарк Polydera: trueform 18.0 мс, MeshLib 87.6 мс,
  Manifold 120.3 мс [R2-S9]. Это сравнение **нативных ядер через Python**, а не
  языков; более того, сайт продвигает собственный trueform.

### 1.5 Что легко испортить

* `target-cpu=native` может как ускорить, так и замедлить: на старом Piledriver
  найдён случай регрессии в 1.5–2× [R2-S17].
* Сравнение энергии по языкам ненадёжно: разбор показывает, что широко цитируемое
  «C++ на 56% энергозатратнее C» — среднее, а не медиана (медиана 1.03), и что
  авторы не учитывали число задействованных ядер [R2-S18].
* Станды устаревают: Benchmarks Game работает на Ivy Bridge 2012 года [R2-S6],
  поэтому абсолютные секунды нельзя переносить на современные CPU.

---

## 2. Rust ↔ Python: где выигрыш настоящий

### 2.1 PyO3 — доминирующий путь для вычислительного ядра

PyO3 позволяет держать объекты Python-владельными и передавать их в Rust без
копирования данных; `clone()` на `Py<T>` — это инкремент счётчика ссылок
[R4-S9]. Для NumPy есть `PyReadonlyArray`/`PyReadwriteArray` и `as_array()`, то есть
zero-copy заимствование массивов [R4-S10]. Это ровно наш домен: вершины,
треугольники, нормали, поля SDF.

Главные правила из источников:

* **Батчить.** Один вызов на массив/меш, а не на вершину. В tokenizers v1 переход
  к батчам был одним из компонентов ускорения 3–30× [R4-S23].
* **Не возвращать массивы через геттеры с `.to_owned()`** — это копия на каждом
  обращении [R4-S9].
* **`cast` вместо `extract`**, когда не нужна богатая конверсия ошибки [R4-S15].
* **`intern!`** для повторяющихся имён атрибутов и ключей [R4-S15].
* **`Python::detach`**, чтобы отпустить GIL на долгой CPU-работе [R4-S15].
* Всегда release: иначе теряется до ~26× [R4-S9].

### 2.2 Чего источники не доказали

Абсолютная стоимость одного PyO3-вызова в нс/мкс на современной машине в открытых
первоисточниках **не найдена**. Часто встречающиеся «50–200 мкс на вызов» не имеют
методики и противоречат профилированию из кейса Ohad Ravid [R4-S9, R4-S15].
Фраза «less than a millisecond» в документации PyO3 относится к attach/detach
интерпретатора, а не к стоимости вызова [R4-S15].

Прямого сравнения PyO3 против Cython, CFFI API-режима и ctypes по времени вызова
тоже не найдено. Это честный пробел, а не повод выдумывать число.

### 2.3 Free-threaded Python и Stable ABI

PyO3 поддерживает free-threading с 0.23, opt-out — с 0.28; для free-threaded сборок
используется `gil_used = true` и `Py_MOD_GIL_NOT_USED` [R4-S1]. Для Stable ABI есть
`abi3`, а с Python 3.15/PyO3 0.29 — `abi3t` для обоих режимов [R4-S3, R4-S7].
Налог free-threading оценён в **1–8%** на pyperformance, но это не геометрическая
нагрузка [R4-S6].

Практическая схема, если она понадобится: три колеса (обычное, free-threaded и
free-threaded с abi3t), сборка через maturin [R4-S8].

### 2.4 Альтернативы границе

* CFFI: ABI-режим «slow», API-режим «massively faster» [R4-S11].
* DLPack: минималистичный стабильный C ABI для обмена тензорами между фреймворками
  [R4-S21]; конкретных бенчмарков обмена в открытых источниках не найдено.
* Отдельный бинарник/IPC: сырой Unix domain socket **4–11 мкс**, gRPC
  **116–167 мкс** на вызов [R4-S24]. Для мелких операций JSON/IPC проигрывает
  PyO3; для больших независимых задач выигрывает изоляция.
* RustPython как production-замена CPython не подтверждён.

### 2.5 Что дают реальные проекты

* Pydantic v2: **4–50×**, ~17× к v1.9.1 [R4-S12] — внутренний бенчмарк без
  опубликованной методики и железа.
* uv: **8–10×** resolve/install, **80–115×** в отдельных сценариях [R4-S13] —
  тёплый и холодный кэш, железо не указано; это отдельный бинарник, не расширение.
* Hugging Face tokenizers: **3–30×** encode/decode [R4-S23] — самый аккуратный
  замер: явный метод, проверка вывода, пининг ядер. Но это RC, выигрыш получен
  алгоритмами (SIMD-битстримы, кэш слов, отсутствие аллокаций), и Python-привязки
  в замер не входили.

---

## 3. Rust для нейросетей

### 3.1 Зрелость экосистемы

* **Candle** — minimalist ML framework, цели включают serverless inference и
  убрать Python из production [R3-S1].
* **Burn** — JIT, автоматическое fusion ядер, backend CubeCL/Flex; LibTorch убран
  из main [R3-S2].
* **mistral.rs** — 45+ архитектур, GGUF/GPTQ/AWQ/HQQ/FP8, PagedAttention, NCCL TP
  [R3-S3].
* **ort** — прежде всего обёртка над ONNX Runtime [R3-S4].
* **tract** — движок Sonos, собственные SIMD micro-kernels [R3-S6].
* **tch-rs** — тонкая обёртка над C++ PyTorch/libtorch [R3-S7].
* **llama-cpp-rs/ggml** — тот же C/C++-движок, что и в Python [R3-S14, R3-S15].

### 3.2 Инференс

**Общий бэкенд — 1.0×.** tch-rs, ort, llama-cpp-rs и ggml вызывают тот же C/C++-код,
что и Python. Ускорения «от языка» здесь быть не может. Все «105 t/s» в README
llama-cpp-rs — заслуга llama.cpp, не Rust [R3-S14].

**Нативный Rust против C++:** mistral.rs/Candle против llama.cpp на одинаковой
квантизации Q8 — **1.1–1.3×** на декодировании и **1.25–2.8×** на prefill
[R3-S5]. Это реальный, но скромный выигрыш конкретной пары движков.

**Против Python-стека:** mistral.rs против vLLM на плотной модели BF16 быстрее на
**6–33%** по декодированию, но на MoE BF16 prefill **медленнее в 6–13 раз**
[R3-S5]. Причина структурная: vLLM/PyTorch используют cuBLAS/CUTLASS/Triton,
Python-overhead амортизируется на больших батчах, а Rust-ядра менее зрелы. Часть
строк этого отчёта несинхронна: часть запусков переделывалась после фикса.

### 3.3 Обучение

Единственный найденный сквозной опыт (модель 0.43B, 2 млрд токенов, один H100):
автор оценивает Rust как **«в 10–15 раз медленнее настроенного PyTorch»** — это
оценка, не измерение [R3-S27]. Прямые измерения ещё жёстче: backward Burn на уровне
~3% теоретического GPU-throughput, training loop — **36.5× медленнее** PyTorch.
Автор описывает пять дефектов Candle и три дефекта Burn, каждый из которых
«компилируется, запускается, даёт гладко падающий loss и ничему не учит», потратил
$164 и в итоге остался обучать на PyTorch [R3-S27].

**Вывод: обучение на Rust сегодня — исследовательский риск, не production-путь.**

### 3.4 Где Rust в ML действительно выигрывает

* CPU-bound обвязка и пайплайны: PyO3 + rayon дают **14.5×** к чистому Python
  [R3-S18].
* Старт модели: safetensors с ленивой загрузкой — **13×** [R3-S9].
* Холодный старт, размер образа, статически слинкованный бинарник, предсказуемая
  память, отсутствие Python runtime в контейнере [R3-S1, R3-S10, R3-S27]. Это не
  t/s, а операционная простота — для on-device и serverless она может быть важнее.

Итог: **train in Python, serve in Rust** — не компромисс, а рациональное разделение
по сильным сторонам экосистем.

---

## 4. Геометрия и 3D: что даёт исследование

Прямого сопоставимого замера «Rust-меш-ядро против numpy/trimesh/open3d/Blender»
в открытых источниках **не найдено**. Поэтому наши собственные замеры на пяти
реальных 3MF — основной численный результат; они вынесены в
[`geo-engine/BENCH-2026-12-08.md`](geo-engine/BENCH-2026-12-08.md).

Что подтверждается источниками:

* **parry3d/BVH** — зрелая библиотека с Binned/PLOC, SAH, workspace и refit
  [R1-S1]. Заявления «~10× для 1 000 объектов, ~100× для 10 000» — вендорская проза
  без методики, не измерение.
* **meshoptimizer** — codecs 3–6 ГБ/с, сжатие 2–4×, готовые repair API
  (`analyze_mesh`, `sanitize`, `fill_holes`, `weld`, `repair_topology`, `orient`)
  [R1-S3, R1-S4]. Но это эвристики, не топологическая гарантия; воксельный ремешер
  помечен experimental.
* **Manifold** — гарантированная manifoldness по построению, broad phase O(n log n),
  триангуляция O(n²) [R1-S15, R1-S25]. Для production-ремонта это надёжнее
  эвристик, но это отдельная зависимость.
* **robust** покрывает `orient2d/orient3d/incircle/insphere`, но не
  triangle-triangle intersection, self-intersection и winding number [R1-S20].
  Эти предикаты для полного валидатора придётся добавлять отдельно.
* **Marching cubes/SDF в Rust** — ранние `isosurface`/`mcubes` без гарантий и чисел
  [R1-S27, R1-S28]; Python-эталон skimage (Lewiner/MC33) зрелее [R1-S19].
* **B-rep/STEP/CAD** — зрелой замены OpenCASCADE на Rust нет: truck молод,
  occt-rs нестабилен и AGPL-3.0 [R1-S5, R1-S12].
* **3MF** — `threemf` умеет в основном писать; Bambu production extension,
  материалы, components/build items и чтение требуют собственного или внешнего
  решения [R1-S24].

Для geo-engine это означает: текущее ядро правильно закрывает быстрый предварительный
анализ (топология, толщина, ориентация, SDF, GLB/3MF), но не претендует на
гарантированный ремонт, самопересечения и CAD.

---

## 5. Рекомендация для этого проекта

1. **Оставить Python как внешний слой:** скрипты, исследования, обучение,
   визуализация, Blender, Jupyter.
2. **Держать горячее ядро на Rust:** уже реализованные `check`, `check-batch`, `sdf`,
   GLB/3MF-загрузка, BVH-толщина и surface nets. Наши замеры показывают 5–14× на
   реальных 3MF и до 20× на SDF-поле.
3. **Если позже появится вызов ядра из Python — делать PyO3-расширение с батчингом
   и zero-copy массивами**, а не JSON на каждый треугольник. MCP/CLI сейчас подходит
   для редких крупных операций; для миллионов мелких вызовов нужен PyO3.
4. **Не переносить обучение нейросетей на Rust.** Для инференса — Rust, если задача
   CPU-bound/on-device; для GPU — сравнение конкретных движков, не языков.
5. **Не обещать универсальный множитель.** В отчётах всегда указывать: профиль
   сборки, число потоков, алгоритмы, версии, наличие BLAS/GPU и методику.

## Ограничения исследования

* Большинство бенчмарков — самоотчёты проектов; независимой репликации часто нет.
* Нет единого открытого меш-бенчмарка Rust vs Python; наши цифры — один прогон на
  одной машине, без контроля турбо-частот и фоновой нагрузки.
* Не найдены: абсолютная стоимость PyO3-вызова, прямое сравнение PyO3/Cython/CFFI
  по вызовам, замеры DLPack, Windows-специфичные накладные расходы линковки.
* Академические статьи по энергоэффективности и производительности не открывались
  напрямую и в реестр не включены.
* Цифры по GPU-движкам быстро устаревают; дата и версии зафиксированы в реестре.

---

## Приложение. Реестр 104 уникальных открытых источников

Нумерация `R1…R4` соответствует потокам исследования; `S…` — локальный номер
в исходном реестре. Для трёх пересечений показаны оба идентификатора.

| # | Источник(и) | Страница | Что подтверждает |
|---|---|---|---|
| 1 | R1-S1 | [Bvh` (parry3d-f64)](https://docs.rs/parry3d-f64/latest/parry3d_f64/partitioning/bvh/struct.Bvh.html) | Binned vs PLOC, `BvhWorkspace`, SAH insert, refit O(n), `optimize_incremental` (~5% leaves, <1 ms/10k leaves target), `traverse_bvtt_single_tree`, ~64 B per child pair, O(n log n)/O(log n); speedup claims flagged as… |
| 2 | R1-S2 | [PERFORMANCE.md](https://github.com/timschmidt/csgrs/blob/main/PERFORMANCE.md) | All csgrs numbers: box construct 36.157→28.308 us, center 23.768→3.400 us, sphere translate, shear, f32/f64 graphics export, ray intersections 32.851→30.819 ms, 46/54 vs CGAL, 53/54 vs OpenCascade, geomean 0.789×, 3 072… |
| 3 | R1-S3 | [meshoptimizer](https://meshoptimizer.org/) | vertex decoder 3–6 GB/s, ZEROCOPY +10%, compression 2–4× / 1–1.2 B per triangle, FIFO vs adaptive vertex cache, voxel remesh 4..256 + closed output + experimental flag + thin-feature losses, analyzers… |
| 4 | R1-S4 | [meshoptimizer-rs](https://docs.rs/meshoptimizer-rs/latest/meshoptimizer_rs/) | byte-identical pure-Rust port, safe Rust, no_std, typed errors, fallible `Workspace` + `Limits`, repair API: `analyze_mesh`, `sanitize`, `fill_holes`, `weld`, `repair_topology`, `orient`, `VisibleMesh |
| 5 | R1-S5 | [truck](https://github.com/ricosjp/truck) | crate list (truck-base/geometry/topology/polymesh/meshalgo/shapeops/stepio/modeling), truck-base depends on cgmath, young CAD kernel |
| 6 | R1-S6 | [glam](https://docs.rs/glam/latest/glam/) | ns/op benchmarks on Intel Core i7-4710HQ (Mat3/Mat3A/Affine2/Mat4/Affine3A inverse, mul, transforms), layout/alignment (Vec3 12 B, Vec3A 16 B align 16, Mat3 36 B, Mat3A 48 B), SSE2/NEON/simd128, no runtime validity… |
| 7 | R1-S7 | [faer](https://docs.rs/faer/latest/faer/) | decompositions (LLᵀ, LBLᵀ, LU, QR, col-piv QR, SVD, eigen), sparse solvers, rayon-based global parallelism via `Par`, explicit «not for low-dim graphics vectors», unspecified eigenvalue order |
| 8 | R1-S8 | [kiddo](https://docs.rs/kiddo/latest/kiddo/) | immutable vs mutable k-d trees, bucket-32 limitation, rayon batch queries, SIMD nightly-only, unspecified batch scheduling |
| 9 | R1-S9 | [nalgebra](https://docs.rs/nalgebra/latest/nalgebra/) | generic compile-time/runtime-dim LA, transforms, factorizations, sparse, SIMD traits; self-described «still lacks a lot of features» |
| 10 | R1-S10 | [parry3d](https://docs.rs/parry3d/latest/parry3d/) | parry3d::math` = «wrapping glam types»; re-exports `glamx` 0.3.0, `simba` 0.10.2, `either`; f32 vs f64 crate variants |
| 11 | R1-S11 | [parry](https://github.com/dimforge/parry) | project maturity, parallel batch insert, license, glam-based math stack |
| 12 | R1-S12 | [occt-rs](https://github.com/occt-rs/occt-rs) | «Status: Early development. No stable API yet.», dynamic-link-only (LGPL 2.1), crate under AGPL-3.0 with CLA proprietary-relicensing clause |
| 13 | R1-S13 | [trimesh.ray](https://trimesh.org/trimesh.ray.html) | existence of two interchangeable backends: `trimesh.ray.ray_triangle` (native) and `trimesh.ray.ray_pyembree` (embreex) |
| 14 | R1-S14 | [open3d.t.geometry.RaycastingScene](https://www.open3d.org/docs/latest/python_api/open3d.t.geometry.RaycastingScene.html) | «A scene class with basic ray casting and closest point queries… builds an internal acceleration structure»; CPU + SYCL GPU; `nthreads` (0 = automatic) for scene build; `add_triangles` returning geometry ID |
| 15 | R1-S15 | [manifold](https://github.com/elalish/manifold) | «primary goal is reliability: guaranteed manifold output without caveats or edge cases. Our secondary goal is performance…»; bindings table; native Rust port `manifold-rust` («passes Manifold's full test suite with… |
| 16 | R1-S16, R3-S21 | [rayon](https://docs.rs/rayon/latest/rayon/) | «lightweight and convenient», data-race-free guarantee, runtime workload-based parallelism, high-level vs custom task constructs, `par_sort`, `par_extend |
| 17 | R1-S17 | [ParallelIterator` in rayon::iter](https://docs.rs/rayon/latest/rayon/iter/trait.ParallelIterator.html) | **«unlike a sequential `fold` operation, the order in which `op` will be applied to reduce the result is not fully specified. So `op` should be associative or else the results will be non-deterministic»** (reduce,… |
| 18 | R1-S18 | [trimesh.ray.ray_triangle](https://trimesh.org/trimesh.ray.ray_triangle.html) | **«A basic slow implementation of ray- triangle queries»**; «Precomputes an r-tree for each triangle on the mesh»; broad phase via `rtree.Index` + per-ray AABB (`ray_bounds`, `ray_triangle_candidates`);… |
| 19 | R1-S19 | [skimage.measure](https://scikit-image.org/docs/stable/api/skimage.measure.html) | marching_cubes`: Lewiner «faster, resolves ambiguities, and guarantees topologically correct results» vs Lorensen; «written in Cython, ported from Lewiner's C++ implementation»; volume «Will internally be converted to… |
| 20 | R1-S20 | [robust](https://docs.rs/robust/latest/robust/) | Shewchuk adaptive-precision predicates: `orient2d`, `orient3d`, `incircle`, `insphere`; «adaptive» increases precision only when needed; accepts f32 and f64, converted to f64 internally (exact per IEEE-754 §5.3);… |
| 21 | R1-S21 | [Ray Casting](https://www.open3d.org/docs/latest/tutorial/geometry/ray_casting.html) | rays as 6D tensors with `dtype=o3d.core.Dtype.Float32`; `cast_rays` returns `t_hit`, `geometry_ids`, `primitive_ids`, `primitive_uvs`, `primitive_normals`; `RaycastingScene.INVALID_ID`; arbitrary leading dimensions… |
| 22 | R1-S22 | [BMesh Module (bmesh)](https://docs.blender.org/api/current/bmesh.html) | «The features exposed closely follow the C API»; «**Disk** and **Radial** data is not exposed by the Python API since this is for internal use only»; Python owns converted data; memory caution with multiple BMesh… |
| 23 | R1-S23 | [stl_io](https://docs.rs/stl_io/latest/stl_io/) | reads ASCII and binary STL «in a safe manner», writing limited to binary; `IndexedMesh`/`IndexedTriangle` (compact indexed form), `Triangle`, `TriangleIterator`, `create_stl_reader(...).size_hint()` for triangle-count… |
| 24 | R1-S24 | [threemf](https://docs.rs/threemf) | **«functionality is limited to writing 3MF files, and only the most basic features of 3MF are supported. Adding support for reading 3MF files… is very desirable»**; links to 3MF spec and OPC |
| 25 | R1-S25 | [Manifold Library](https://github.com/elalish/manifold/wiki/Manifold-Library) | manifoldness definition from 3MF Core §4.1 (verbatim quote); «topology is exact, while geometry is inexact»; no exact-arithmetic kernel; symbolic perturbation; BVH broad phase O(n²)→O(n log n), GPU-parallel, Thrust;… |
| 26 | R1-S26 | [trimesh.repair](https://trimesh.org/trimesh.repair.html) | broken_faces` (faces breaking watertight status), `fill_holes` («may result in bad answers if the holes are non convex!»), `fix_inversion`, `fix_normals` («Really only meaningful on watertight meshes»), `fix_winding`,… |
| 27 | R1-S27 | [isosurface](https://docs.rs/isosurface) | «Algorithms for extracting meshe data from isosurfaces»; modules `linear_hashed_marching_cubes` (marching cubes over a linear hashed octree), `marching_cubes`, `point_cloud`, `math`, `source` (traits); no performance or… |
| 28 | R1-S28 | [mcubes](https://docs.rs/mcubes) | «Implements the Marching Cubes algorithm for generating Isosurfaces from volume data»; `MarchingCubes`, `Mesh`, `Vertex`, `MeshSide`; no parallelism or topology guarantees documented |
| 29 | R2-S1 | [Build Configuration - The Rust Performance Book](https://nnethercote.github.io/perf-book/build-configuration.html) | dev→release 10–100x; LTO +10–20%; PGO +10%; codegen-units=1; fat LTO «not always»; альтернативные аллокаторы; target-cpu=native; debuginfo −20–40% времени dev-сборки; lld с 1.90; «Benchmark all changes, one at a time». |
| 30 | R2-S2 | [[Benchmarking] Performance Analysis: Octane (Rust) vs Python/NumPy – CPU Baseline & Optimization Roadmap](https://github.com/lubluniky/octane/issues/14) | 2.1M vs 0.29M steps/s; латентность шага 15.4x; GAE 8.5–9x за счёт SIMD; ~30% памяти Python; NumPy быстрее Candle/Rust на MatMul 1024×1024 из-за OpenBLAS/MKL; воспроизводимый baseline в `docs/bench_baseline_v0.1.0.txt`. |
| 31 | R2-S3 | [Measured : Which programming language is fastest? (Benchmarks Game)](https://benchmarksgame-team.pages.debian.net/benchmarksgame/index.html) | структура наборов, список A-vs-B сравнений, ссылки на страницы энергоэффективности и startup-warmup, ссылка на arXiv 2410.05460 о ярлыках «язык vs реализация». |
| 32 | R2-S4 | [Exploring PGO for the Rust compiler](https://blog.rust-lang.org/inside-rust/2020/11/11/exploring-pgo-for-the-rust-compiler/) | −5% инструкций, −10…16% времени сборки (webrender-opt −15%, style-servo-opt −14%, serde-check −15%), PGO только LLVM-части без значимых регрессий, check-сборки без выигрыша, время сборки почти утроилось, отказ от 10%… |
| 33 | R2-S5 | [n-body - Which programs are fastest?](https://benchmarksgame-team.pages.debian.net/benchmarksgame/performance/nbody.html) | Rust #9 2.19 с / 3 023 КБ; C gcc #9 2.10 с; C++ g++ #0 2.15 с; C# naot 3.13 с; Julia 3.80 с; Go 6.39 с; Python 3 отсечён по лимиту (≥6 мин) / 12 198 КБ. |
| 34 | R2-S6 | [How programs are measured](https://benchmarksgame-team.pages.debian.net/benchmarksgame/how-programs-are-measured.html) | BenchExec с 2025, cgroups, изоляция сети, очистка кэшей и swap, первый замер отбрасывается, best-of-12 / 95% CI, cutoff 5–10 мин; железо i5-3330 / 15.8 ГиБ / 2 ТБ SATA / Ubuntu 24.04; медианы make-time (Rust 10.29 с) и… |
| 35 | R2-S7 | [startup warmup" (n-body)](https://benchmarksgame-team.pages.debian.net/benchmarksgame/performance/nbodyinprocess.html) | wall-clock против in-process: Python ≈1.06 с на старт+остановку, C/Rust ≈7 мс; прогрев C 5.536→5.533, Python 513.793→515.733, Java 7.595→7.225; 10.9% запусков не достигают установившейся производительности. |
| 36 | R2-S8 | [JSON Parser Benchmarks: 16 Libraries in 7 Languages](https://jsoneditor.net/benchmarks/json-parsers) | МБ/с: simdjson C++ 4200, simd-json Rust 2400, sonic-cpp 2100, orjson Python 550, serde_json Rust 380, ujson 320, stdlib json.dumps 90; оговорка ±10–20% и «end-to-end throughput is usually half what the parser claims». |
| 37 | R2-S9 | [Python Mesh Boolean Library Comparison and Benchmarks — 2026](https://polydera.com/algorithms/python-mesh-boolean-libraries-2026) | trueform 0.9.8 18.0 мс (1.0x), MeshLib 3.1 87.6 мс (4.9x), Manifold 3.5 120.3 мс (6.9x), нативный драйвер trueform 15.7 мс; M4 Max, CPython 3.13, 1000 пар Thingi10K, best-of-5; явное указание, что все три — нативные… |
| 38 | R2-S13, R4-S9 | [Making Python 100x faster with less than 100 lines of Rust](https://ohadravid.github.io/posts/2023-03-rusty-python/) | 293.41 мс → 23.44 (12.50x) → 6.29 (46.53x) → 2.90 мс (101.16x); debug-сборка 609.46 мс; PyPy с прогревом 1495.81 мс; `OPENBLAS_NUM_THREADS=1`, 10 итераций. |
| 39 | R2-S10 | [Some benchmarks of different languages" (README)](https://github.com/kostya/benchmarks) | JSON: Rust Serde Custom 0.105 с vs Serde Typed 0.113 vs Serde Untyped 0.603 vs CPython UltraJSON 0.612 vs stdlib json 0.882, simdjson C++ 0.053; Matmul: NumPy 0.078 vs Rust ndarray 0.091 vs наивный Rust 3.040, C/gcc… |
| 40 | R2-S11 | [Optimized Rust is Still Slower Than Python+NumPy](https://news.ycombinator.com/item?id=35379811) | ряд Python 1x / NumPy 7x / Rust 100x / новый NumPy 350x; объяснение через MKL/BLAS; ветка помечена [flagged], 35 баллов, 13 комментариев. |
| 41 | R2-S12 | [parallel Rust k-means - benchmarking a clustering rewrite against NumPy and scikit-learn](https://www.nilesh42.science/posts/parallel-rust-kmeans-rewrite/) | 648 прогонов, M4 Max, rustc 1.87.0 / NumPy 2.4.5 / sklearn 1.8.0 / OpenBLAS 0.3.33; serial Rust 4.5x, parallel 5.1x, sklearn 0.44x; 14.5x → ~3.5x по n; sklearn выигрывает в 4/54 ячеек; rayon максимум 1.318x, 0.725x при… |
| 42 | R2-S14 | [Use fat LTO for compiling `rustc](https://github.com/rust-lang/rust/pull/103453) | регрессия инструкций +2.2% [0.4%, 5.2%] на 184 основных и +2.3% [0.3%, 8.6%] на 148 вторичных бенчмарках; улучшения −0.6% / −1.2%; Max RSS −1.9%; цитата Noratrieb «Thin LTO can easily result in *faster* performance than… |
| 43 | R2-S15 | [Rust vs C++ g++ - Which programs are fastest?](https://benchmarksgame-team.pages.debian.net/benchmarksgame/fastest/rust-gpp.html) | Rust 1.84.1 (LLVM 19.1.5) vs g++ 14.2.0; reverse-complement 0.55/0.76, regex-redux 0.78/1.14, spectral-norm 0.72/0.72, fasta 0.78/0.78, n-body 2.19/2.15, mandelbrot 0.95/0.89, fannkuch-redux 3.81/3.33, k-nucleotide… |
| 44 | R2-S16 | [Profile-guided Optimization - The rustc book](https://doc.rust-lang.org/rustc/profile-guided-optimization.html) | воркфлоу instrumentation и sampling, `-Cprofile-generate`/`-Cprofile-use`/`-Cprofile-sample-use`, `llvm-profdata`, несовместимость профилей, требование opt-level 2+ и `llvm-tools-preview`, ограничение `cargo-pgo`,… |
| 45 | R2-S17 | [Slower code with \"-C target-cpu=native\](https://internals.rust-lang.org/t/slower-code-with-c-target-cpu-native/17315) | AMD FX-8320 (bdver2), 1.5–2x медленнее с native; изоляция до AVX; perf stat: SSE 1.12 insn/cycle / 0.02% backend idle vs AVX 0.07 insn/cycle / 87.45% backend idle / 12.67 stalled cycles; цитата Agner Fog про 256-битные… |
| 46 | R2-S18 | [Energy efficiency of programming languages (Benchmarks Game)](https://benchmarksgame-team.pages.debian.net/benchmarksgame/energy-efficiency.html) | критика Pereira et al. (SLE'17): 1.56 для C++ получено из среднего, медиана 1.03, geomean 1.34; несвязка энергии и времени на fannkuch-redux (Lua vs Perl); одиночный выброс regex-redux 12x; ссылка на doi… |
| 47 | R2-S19 | [codegen-units + ThinLTO is not as good as codegen-units = 1](https://github.com/rust-lang/rust/issues/47745) | перечень документированных потерь качества кода при ThinLTO + codegen-units: «2x benchmark loss in rayon-hash from multiple codegen-units» (#47665), «35% performance regression in generated code since 1.24» (#53833),… |
| 48 | R2-S20 | [Hash digest performance (Rust vs. Python) - code review](https://users.rust-lang.org/t/hash-digest-performance-rust-vs-python/89686) | 229 МБ файл, MacBookPro M1, rustc 1.67.1: Rust `sha256` crate 0.99 с vs Python `hashlib` 0.19 с (5.2x медленнее); `sha2` напрямую 0.77 с; `sha2` + asm-aarch64 0.17–0.19 с; `ring` 0.15–0.16 с; `RUSTFLAGS="-C… |
| 49 | R3-S1 | [candle](https://github.com/huggingface/candle) | «minimalist ML framework for Rust»; «make serverless inference possible»; «remove Python from production workloads… the GIL is a notorious source of headaches»; MKL/Accelerate/CUDA+NCCL/WASM;… |
| 50 | R3-S2 | [burn](https://github.com/tracel-ai/burn) | «JIT-compiles streams of tensor operations, performing automatic kernel fusion»; «recompiles in under 5 seconds»; «LibTorch was deprecated in 0.22.0 and has been removed from main»; CubeCL + Flex; burn-onnx ограничен;… |
| 51 | R3-S3 | [mistral.rs README](https://raw.githubusercontent.com/EricLBuehler/mistral.rs/master/README.md) | 45+ архитектур; ISQ/GGUF/GPTQ/AWQ/HQQ/FP8/BNB; PagedAttention; NCCL TP; «would not be possible without the excellent work at Candle»; v0.9.5 paged attention на Metal |
| 52 | R3-S4 | [ort README](https://raw.githubusercontent.com/pykeio/ort/main/README.md) | «primarily a wrapper for Microsoft's ONNX Runtime library, but offers support for other pure-Rust runtimes»; ORT v1.31.0; пользователи (TEI, Google Magika, FastEmbed-rs, retto) |
| 53 | R3-S18, R4-S4 | [Parallelism](https://pyo3.rs/main/parallelism.html) | GIL и `Python::detach`; rayon; free-threaded Python с 3.14; бенчмарк word count (1.9972 / 8.0035 / 8.4511 / 28.9604 мс); предупреждение о дедлоке и отсутствии ускорения при удержании GIL |
| 54 | R3-S5 | [mistral.rs v0.8.2 benchmark report](https://raw.githubusercontent.com/EricLBuehler/mistral.rs/master/releases/v0.8.2/report.md) | Полная методика, версии/коммиты/драйверы, таблицы Q8 vs llama.cpp и BF16 vs vLLM; оговорка о неперезапущенных comparison-строках; лучшая 2.793×, худшая 0.075× |
| 55 | R3-S6 | [tract](https://raw.githubusercontent.com/sonos/tract/main/README.md) | «Sonos' neural-network inference engine»; ONNX+NNEF; tract-linalg «Hand-rolled SIMD micro-kernels»; tract-OPL; rustc ≥1.91; таблица относительных ускорений (GTCRN 12.1×, Parakeet 14.7×, Llama 3.2 3B 1.8×); Python/Go… |
| 56 | R3-S7 | [tch-rs](https://raw.githubusercontent.com/LaurentMazare/tch-rs/main/README.md) | «thin wrappers around the C++ PyTorch api (a.k.a. libtorch)»; libtorch v2.15.0; «Compilation is slow, torch-sys seems to be rebuilt every time»; Windows только MSVC; tch-ext для вызова Rust из Python |
| 57 | R3-S8 | [tokenizers](https://raw.githubusercontent.com/huggingface/tokenizers/main/README.md) | «SOTA tokenization library»; Rust — эталон; bitcannon (MICRO'25, 10.1145/3725843.3756052); «No SIMD is required»; runtime-диспетчеризация AVX-512 VBMI→SSE4.1; NEON baseline; 325 КБ gzip; роадмап dlpack + zero-copy batch… |
| 58 | R3-S9 | [safetensors](https://raw.githubusercontent.com/huggingface/safetensors/main/README.md) | Спецификация формата; таблица сравнения с pickle; «No format is really zero-copy in ML»; BLOOM 8 GPU 10 мин → 45 с; написан на Rust |
| 59 | R3-S10 | [text-embeddings-inference](https://raw.githubusercontent.com/huggingface/text-embeddings-inference/main/README.md) | Rust-сервис; «Flash Attention, Candle and cuBLASLt»; dynamic batching; «Small docker images and fast boot times»; матрица бэкендов и compute capability; бенчмарки только как изображения |
| 60 | R3-S11 | [burn-bench](https://raw.githubusercontent.com/tracel-ai/burn-bench/main/README.md) | Харнесс (`cargo bb run -b unary -D wgpu`), публикация по версиям/веткам/коммитам, `--builds default no-fusion`, CI на `g2-standard-4`; числовых результатов нет |
| 61 | R3-S12 | [Reduced Memory Usage: Burn's Rusty Approach to Tensor Handling](https://tracel.ai/blog/burn-rusty-approach-to-tensor-handling/) | Таблицы Burn 0.6.0 vs PyTorch (softmax/MLP, inference/autodiff, CPU/GPU); «Burn doesn't support fused operations… PyTorch is likely to be faster…»; «PyTorch appears to be faster and requires less memory to compute… |
| 62 | R3-S13 | [ndarray 0.17.2](https://docs.rs/ndarray/latest/ndarray/) | MSRV 1.64; фичи `rayon`/`blas`/`matrixmultiply-threading`/`approx`/`serde`; «Performance of an operation depends on the memory layout»; ndarray-linalg/stats/rand/nshare |
| 63 | R3-S14 | [llama-cpp-rs](https://raw.githubusercontent.com/utilityai/llama-cpp-rs/main/README.md) | llama-cpp-2`; «very close to raw bindings, and does not follow semver meaningfully»; Llama-2-7B Q4_K_M на RTX 3090: 105.65 t/s decode, 131.35 t/s prompt eval, 727.50 ms load, 3.80 GiB, 33/33 слоя |
| 64 | R3-S15 | [ggml](https://raw.githubusercontent.com/ggml-org/ggml/master/README.md) | «Plain C/C++ implementation without any dependencies»; SIMD x86/ARM/RISC-V; «2- to 8-bit integer quantization, plus MXFP4 and NVFP4»; «Zero memory allocations during runtime» |
| 65 | R3-S16 | [Execution providers](https://ort.pyke.io/perf/execution-providers) | Цепочка fallback EP; CUDA ≥13.2 / cuDNN ≥9.23; матрица compute capability (7.5/8.x/9.x/12.x, Jetson Orin/Thor, Grace Hopper/Blackwell, DGX Spark); «The WebGPU EP is experimental and may produce incorrect… |
| 66 | R3-S17 | [I/O Binding](https://ort.pyke.io/perf/io-binding) | «copying data between the device and CPU takes up a considerable amount of inference time»; bind_input/bind_output/bind_output_to_device; три выигрыша (тензор на GPU, копия один раз, pinned memory) |
| 67 | R3-S19 | [Polars](https://raw.githubusercontent.com/pola-rs/polars/main/README.md) | «analytical query engine written in Rust»; «multi-threaded, vectorized (SIMD) execution»; «Apache Arrow Columnar Format for zero-copy data sharing»; py-polars через maturin; `LTS_CPU=1`; GPU-ускорение; spill to disk |
| 68 | R3-S20 | [Native Rust implementation of Apache Arrow and Apache Parquet](https://raw.githubusercontent.com/apache/arrow-rs/main/README.md) | Крейты arrow/arrow-flight/parquet/parquet_derive; ежемесячные релизы; скользящий MSRV; datafusion/ballista/object_store; little-endian only |
| 69 | R3-S22 | [std::simd](https://doc.rust-lang.org/nightly/std/simd/index.html) | nightly-only `portable_simd` #86656; «compiles for every target»; «compile to the best available SIMD instructions»; «Consistency between targets is not compromised»; std::arch иногда быстрее |
| 70 | R3-S23 | [Triton](https://raw.githubusercontent.com/triton-lang/triton/main/README.md) | «language and compiler for writing highly efficient custom Deep-Learning primitives»; «higher productivity than CUDA… higher flexibility than other existing DSLs»; LLVM-кодогенерация; колеса CPython 3.10–3.14; NVIDIA CC… |
| 71 | R3-S24 | [DLPack: Open In Memory Tensor Structure](https://raw.githubusercontent.com/dmlc/dlpack/main/README.md) | «open in-memory tensor structure for sharing tensors among frameworks»; «We do not intend to implement Tensor and Ops, but instead use this as common bridge» |
| 72 | R3-S25 | [Transformers](https://raw.githubusercontent.com/huggingface/transformers/main/README.md) | «defines each model once, in PyTorch»; «hundreds of architectures share one structure»; Trainer/PEFT/FSDP/tensor parallelism/expert parallelism; квантизация, ядра с Hub, attention-бэкенды; «more than 100 tests»;… |
| 73 | R3-S26 | [PyTorch](https://raw.githubusercontent.com/pytorch/pytorch/main/README.md) | Компоненты torch/autograd/nn/multiprocessing/utils; «not a Python binding into a monolithic C++ framework… deeply integrated into Python»; MKL/cuDNN/NCCL; собственные GPU-аллокаторы; «Extensions Without Pain»;… |
| 74 | R3-S27 | [Training a Language Model End-to-End in Rust: An Experience Report](https://arxiv.org/html/2609.25008v1) | 0.43B, ~2 млрд токенов, 54.6 ч, 1× H100, $164, $82/млрд токенов; «10–15× faster… estimate, not a measurement»; дефекты D1–D5 Candle и три дефекта Burn; backward ~3% теоретического throughput; репро 36.5× медленнее… |
| 75 | R3-S28 | [Tracel \](https://tracel.ai/blog/) | Хронология релизов: Burn 0.22.0 (6 окт 2026, «Faster Builds, Easier Extensions, and Smarter Autotuning»), Burn ONNX 0.21.0 (14 мая 2026), Burn 0.21.0 (7 мая 2026), 5× Faster than Rust Standard Channel (12 мар 2026),… |
| 76 | R3-S29 | [Burn 0.21.0 Release: Up to 8× Lower Framework Overhead, Differentiable Collectives and Improved Kernels](https://tracel.ai/blog/release-0.21.0/) | to_device` 16.4–21.2×, `all_reduce` 6.2–6.3× на 4 CUDA GPU; launch overhead avg 3.4× eager / 5.4× fusion, пик 8.2× (89.19 vs 733.06 ms); GEMV и top-k против LibTorch с проигрышными случаями; `burn.toml`; burn-dispatch… |
| 77 | R3-S30 | [Autotune for GPU Kernels: Ensuring Consistent Peak Performance](https://tracel.ai/blog/autotune-for-gpu-kernels/) | Механика Autotune (первый вызов, бенчмарк всех ядер, кэш по кастомному ключу); ReduceAutotuneKey/MatmulAutotuneKey; бенчмарк на репрезентативном случайном входе; замеры на M2 Pro/Metal 3 (3.88 vs 8.98 ms; 1.36 vs 19.01… |
| 78 | R3-S31 | [State-of-the-Art Multiplatform Matrix Multiplication Kernels](https://tracel.ai/blog/sota-multiplatform-matmul/) | Четыре уровня Tile/Stage/Global/Batch Matmul; «abstractions that incur zero runtime cost»; JIT вместо предкомпиляции; StageEventListener; «extremely challenging without Rust's associated types»; RTX 4080 CUDA «nearly… |
| 79 | R3-S32 | [Improve Rust Compile Time by 108×](https://tracel.ai/blog/improve-rust-compile-time-by-108x/) | Инкрементальная компиляция matmul-бенчмарка 108 s → 1 s; 1m48s → 14 s (family pattern, `FloatExpand`); 14 s → ~5 s (comptime вместо const associated types); 5 s → 1 s (`opt-level = 0`); бинарник 29 МБ → 2.5 МБ; «Less… |
| 80 | R4-S1 | [Supporting Free-Threaded CPython](https://pyo3.rs/v0.30.1/free-threading) | Free-threading с 0.23; opt-out с 0.28; `gil_used = true`; `Py_MOD_GIL_NOT_USED`; глобальные sync-события; `Already borrowed`; «Cannot build extension modules using the limited API» для free-threaded |
| 81 | R4-S2 | [Releases · PyO3/pyo3](https://github.com/pyo3/pyo3/releases) | 0.30.1 как переиздание после проблем CI; MSRV 1.85; удаление 3.8; meson-python; контрибьюторы charliermarsh, konstin, ngoldbaum, mattip |
| 82 | R4-S3 | [Changelog - PyO3 user guide](https://pyo3.rs/main/changelog.html) | abi3t/abi3t-py315 с 0.29.0 (#5807); удаление 3.13t; `no_std` pyo3-ffi; raw-dylib (#5866); `PyModExport`/`PyABIInfo` (#5753); PEP 820 (#6014); фикс METH_STATIC (#6428); инлайнинг (#6474); `as_slice_ptr` + deprecation… |
| 83 | R4-S5 | [PyO3 user guide (index)](https://pyo3.rs/main/) | Rust 1.85+; CPython 3.9+, PyPy 7.3 (3.11+), GraalPy 25.4+ (3.13+); `pyo3 = "0.30.0"`; `crate-type = ["cdylib"]`; список production-примеров и статей |
| 84 | R4-S6 | [Python support for free threading](https://docs.python.org/3/howto/free-threading-python.html) | Накладные расходы free-threaded: ~1% macOS aarch64 … 8% x86-64 Linux на pyperformance; mimalloc; `None` 32 vs 16 байт на AMD64; QSBR; biased/deferred/per-thread refcounting; `sys._is_gil_enabled() |
| 85 | R4-S7 | [PEP 803 – "abi3t": Stable ABI for Free-Threaded Builds](https://peps.python.org/pep-0803/) | abi3t делает PyObject непрозрачным; `Py_TARGET_ABI3T`; тег `abi3.abi3t`; `.abi3t.so`; free-threaded 3.15+ не грузит `.abi3.so`; `Py_mod_abi`; **112 колёс pydantic-core**, 48 cryptography, 60 SciPy; цитаты Gaynor,… |
| 86 | R4-S8 | [Building and distributing abi3t extensions](https://py-free-threading.github.io/abi3t/) | Набор из 3 колёс cp311-abi3 / cp314-cp314t / cp315-abi3.abi3t; maturin 1.14.0 / 1.14.1+; meson-python 0.21.0; setuptools 84.2.0; CFFI 2.1.1+; Cython и nanobind без abi3t; abi3audit не поддерживает; «The ABI also does… |
| 87 | R4-S10 | [numpy 0.30.0 — Rust bindings of NumPy C-API](https://docs.rs/numpy/latest/numpy/) | pyo3 0.30.1, ndarray 0.17.2, nalgebra 0.33.3; `PyReadonlyArray`/`PyReadwriteArray`, `as_array`/`as_matrix`; `AsSliceError` (несмежность **или** рассогласование); `FromVecError`; `PyArrayLike` `AllowTypeChange` vs… |
| 88 | R4-S11 | [Overview — CFFI documentation](https://cffi.readthedocs.io/en/stable/overview.html) | ABI-режим через libffi «slow», API-режим «massively faster»; отпускание GIL перед вызовом C; `ffi.dlopen(None)` не работает на Windows Py3; демонстрация гонок 99960–99980 при `setswitchinterval(.0000001) |
| 89 | R4-S12 | [Introducing Pydantic v2 - Key Features](https://pydantic.dev/articles/pydantic-v2) | 4x–50x, ~17x vs v1.9.1; три причины перехода на Rust; «No pure python implementation»; матрица бинарников; Raspberry Pi; краевая логика может стать медленнее; 26 млн скачиваний/мес |
| 90 | R4-S13 | [uv: Python packaging in Rust](https://astral.sh/blog/uv) | Resolve 0.01 vs 0.60/1.56/3.37 с; install 0.06 vs 0.99/1.90/4.63 с; 8–10x / 80–115x; venv 18.2 мс vs 141.4 мс vs 1.54 с и 4.1 vs 24.1 vs 74.4 мс; «single static binary… no direct Python dependency»; uv — не… |
| 91 | R4-S14 | [pyo3/guide/src — directory listing](https://github.com/PyO3/pyo3/tree/main/guide/src) | Подтвердил наличие `performance.md`, `debugging.md`, `features.md`, `building-and-distribution.md`, `conversions/`, `function-calls.md`, `faq.md`; указал на существование корневого крейта `pyo3-benches/` и каталога… |
| 92 | R4-S15 | [Performance - PyO3 user guide](https://pyo3.rs/main/performance.html) | cast` vs `extract` (дорогая конверсия `PyDowncastError`→`PyErr`); `intern!`; `Bound::py()` zero-cost vs цена проверки в `Python::attach`; vectorcall через Rust-кортежи vs только `tp_call` у… |
| 93 | R4-S16 | [Features reference - PyO3 user guide](https://pyo3.rs/main/features.html) | abi3`/`abi3-pyXY`/`abi3t`/`abi3t-py315`; abi3 не для free-threaded, abi3t с 3.15 для обоих; включение обоих даёт abi3 на ≤3.14 и abi3t на ≥3.15; `extension-module` и `generate-import-lib` устарели;… |
| 94 | R4-S17 | [Debugging - PyO3 user guide](https://pyo3.rs/main/debugging.html) | RUST_BACKTRACE=1`; `rust-gdb`/`rust-lldb`, точка останова на `rust_panic`, `bt full`; cdylib без pretty-printers (rust#96365); `RUSTFLAGS="-g" maturin develop`; предупреждение про pyenv-шимы; Valgrind требует… |
| 95 | R4-S18 | [Building and distribution - PyO3 user guide](https://pyo3.rs/main/building-and-distribution.html) | PYO3_BUILD_EXTENSION_MODULE` вместо `extension-module`; `PYO3_USE_RAW_DYLIB=0`; abi3/abi3t: «PyO3 can't use optimizations which rely on being compiled against a known exact Python version»; ограничения abi3 (buffer API… |
| 96 | R4-S19 | [Buffer Protocol — Python 3.15.2 documentation](https://docs.python.org/3/c-api/buffer.html) | «access that buffer directly and without intermediate copying»; «zero-copy slicing mechanism»; `Py_buffer` — не PyObject; `PyObject_GetBuffer`/`PyBuffer_Release` ровно один раз; флаги… |
| 97 | R4-S20 | [Maturin User Guide — Introduction](https://www.maturin.rs/) | Сборка pyo3/cffi/uniffi и **Rust-бинарников как Python-пакетов**; Python 3.8+, Windows/Linux/macOS/FreeBSD, базовый PyPy/GraalPy; `maturin new/build/develop`; `-r/--release`; manylinux docker или zig; Rust ≥1.64 → glibc… |
| 98 | R4-S21 | [Welcome to DLPack's documentation! — DLPack 0.6.0](https://dmlc.github.io/dlpack/latest/) | Минималистичная стабильная структура, кросс-аппаратная, чистый C ABI; принята NumPy (NEP 47), CuPy, PyTorch, TensorFlow, MXNet, TVM, mpi4py, Paddle, JAX, Hidet; **read-only флаг и boolean dtype ещё в roadmap как… |
| 99 | R4-S22 | [Tokenization in Transformers v5: Simpler, Clearer, and More Modular](https://huggingface.co/blog/tokenizers) | Rust-бэкенд `TokenizersBackend` как дефолт; `PythonBackend` для кастома и легаси; «The Python backend is slower than the Rust backend»; v4: две реализации на модель, расхождения поведения, тесты на паритет |
| 100 | R4-S23 | [tokenizers v1: encode, decode and scaling, measured](https://huggingface.co/blog/tokenizers-v1) | **3–30x** encode vs v0.23, 1 поток, Apple M4 Max (t5-base … gpt2); **76%** линейного на 8 воркерах; метод tokbench (один timing-цикл, загрузка вне замера, FNV-1a верификация, медианы по общим ячейкам, пиннинг на 8… |
| 101 | R4-S24 | [Using gRPC for (local) inter-process communication](https://www.mpi-hd.mpg.de/personalhomes/fwerner/research/2021/09/grpc-for-ipc/) | gRPC unary: медиана 167 мкс (то же ядро) / 116 мкс (другое ядро), p95 178/129, p99 200/142; UDS blocking I/O: 4 мкс / 11 мкс; «about a factor of 10 slower»; AMD EPYC 7402P, CentOS 8, `latency-performance`, gRPC v1.40.0,… |
| 102 | R4-S25 | [Ruff — An extremely fast Python linter and code formatter, written in Rust](https://docs.astral.sh/ruff/) | «10-100x faster than existing linters (like Flake8) and formatters (like Black)»; B. Van de Ven: ~150–200x, 0.2 с vs ~20 с; N. Schrock: «nearly 1000x», pylint 2.5 мин на 4 ядрах M1 vs ruff 0.4 с на dagster 250k LOC;… |
| 103 | R4-S26 | [I wrote one of the fastest DataFrame libraries](https://pola.rs/posts/i-wrote-one-of-the-fastest-dataframe-libraries/) | H2O.ai db-benchmark, 5 ГБ: join 100k/7col — data.table 86 с, Polars 125 с, Spark 509 с, Pandas 746 с; basic groupby 100k/9col — 16/29/35/87 с; advanced groupby — 110/153/-/780 с; «benchmarks age poorly»; Arrow-буферы… |
| 104 | R4-S27 | [Distribution - Maturin User Guide](https://www.maturin.rs/distribution.html) | manylinux docker или zig; auditwheel-реимплементация; patchelf для упаковки shared-библиотек; `--strip`, `--pgo`, `--include-debuginfo` (.pdb/.dSYM/.dwp + `split-debuginfo=packed`), `--generate-stubs` (требует… |
