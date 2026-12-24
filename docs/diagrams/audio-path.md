# Шлях звуку

Етап 2, без нейромережі: на її місці стоїть `Passthrough`, який нічого не змінює.

```mermaid
flowchart TD
    mic["Мікрофон<br/>Windows збирає порцію 10 мс<br/>7 мс"]
    writer["MicWriter<br/>стерео в моно, прибрати зіпсовані числа"]
    ring1[("Буфер мікрофона<br/>до 200 мс")]
    resampler["Ресемплер rubato<br/>48 кГц, кадри по 480<br/>0,7 мс"]
    drift["Регулятор дрейфу<br/>тримає запас 20 мс"]
    denoiser["Denoiser<br/>етап 2: Passthrough<br/>етап 3: DeepFilterNet3, +30 мс"]
    ring2[("Буфер кабелю<br/>до 200 мс")]
    reader["CableReader<br/>моно в усі канали, тиша, якщо звуку немає"]
    winout["Буфер виходу Windows<br/>42 мс"]
    cable["VB-Cable<br/>CABLE Input -> CABLE Output<br/>55 мс"]
    app["Discord, Zoom<br/>ще 16-18 мс, у межу не входить"]

    subgraph t1["Потік колбеку мікрофона (cpal, MMCSS)"]
        writer
    end
    subgraph t2["Потік обробки (tysha-audio, MMCSS)"]
        resampler --> denoiser
        drift -. "співвідношення ±0,1 %" .-> resampler
    end
    subgraph t3["Потік колбеку кабелю (cpal, MMCSS)"]
        reader
    end

    mic --> writer --> ring1 --> resampler
    denoiser --> ring2 --> reader --> winout --> cable --> app
    ring1 -. "скільки чекає" .-> drift
    ring2 -. "скільки чекає" .-> drift
```

- **Затримка** від мікрофона до CABLE Output близько 131 мс для Realtek, медіана 5 запусків. Обидва буфери разом тримають у середньому 20 мс.
- **У колбеках** лише копіювання й атомарні лічильники: без пам'яті, блокувань і логів. Один раз на старті вони просять у Windows пріоритет.

## Хто за цим стежить

```mermaid
flowchart LR
    supervisor["Supervisor<br/>раз на 100 мс"]
    session["Сеанс<br/>два потоки cpal і потік обробки"]
    log["Лог<br/>раз на хвилину"]
    status["Стан для консолі,<br/>потім для вікна"]

    supervisor -- "відкриває за ID, не частіше ніж раз на 2 с" --> session
    session -- "помилка, тиша 2 с, зупинка обробки" --> supervisor
    supervisor --> log
    supervisor --> status
```

Стан «працює» з'являється лише тоді, коли обидва пристрої справді почали кликати колбеки.
