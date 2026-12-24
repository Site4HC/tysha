# Тестові записи

Усі файли у суспільному надбанні або під CC0, тому їх можна зберігати в репозиторії. Записи Романа сюди не додаємо.

## voice.wav

- **Що це:** 12 секунд жіночого голосу англійською, моно, 48 кГц, 16 біт.
- **Звідки:** «Eve's Diary», Part 1, Марк Твен (1906). Читає Esther, запис [LibriVox](https://librivox.org/eves-diary-by-mark-twain/).
- **Ліцензія:** суспільне надбання. [Правила LibriVox](https://librivox.org/pages/public-domain/) і позначка Public Domain на [archive.org](https://archive.org/details/eves_diary_librivox). Автор помер 1910 року.
- **Оригінал:** [eves_diary_1_twain.mp3](https://archive.org/download/eves_diary_librivox/eves_diary_1_twain.mp3), 44,1 кГц, SHA-256 `fd9543861a2920d570b7ede070b0f8f008b05f29aee10f89efb7c21fc5905ef7`.
- **Що змінено:** вирізано фрагмент 75–87 с, перетворено на 48 кГц і WAV. Фрагмент вибрано за довжиною пауз (2,6 с), ще до першого запуску шумозаглушення:

```powershell
ffmpeg -ss 75 -t 12 -i eves_diary_1_twain.mp3 -map_metadata -1 -fflags +bitexact -flags:a +bitexact -ac 1 -ar 48000 -c:a pcm_s16le tests\fixtures\voice.wav
```

- **SHA-256:** `441730fbfde450d9ad81eec088aa3987e9e4a43e72543b707f0680e6eb0d72c5`

## noise_freesound_573577.wav

- **Що це:** 4,9 секунди шуму, моно, 48 кГц, 16 біт. Це хрускіт чипсів: різкі звуки з тихими проміжками, а не рівний гул.
- **Звідки:** «Short crisps eating noise», автор vibritherabjit123, [freesound.org/s/573577](https://freesound.org/s/573577/). Файл узято з [репозиторію DeepFilterNet](https://github.com/Rikorose/DeepFilterNet/tree/7b14b895fe7fc42cab72b4a4c1e49c982bd6404b/assets).
- **Ліцензія:** [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/), вказано на сторінці Freesound і в README DeepFilterNet.
- **Що змінено:** нічого.
- **SHA-256:** `cb367b36e4e9d72d112377dd57bf354e13f0b30f8402c9e841ac47639e773497`

## noise_keyboard_328653.wav

- **Що це:** друк на механічній клавіатурі з перемикачами Kailh Blue, 12 секунд, моно, 48 кГц, 16 біт.
- **Звідки:** «Slower mechanical keyboard typing», автор Exacom, [freesound.org/s/328653](https://freesound.org/s/328653/).
- **Ліцензія:** [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/), вказано на сторінці Freesound.
- **Оригінал:** [mp3 для прослуховування](https://cdn.freesound.org/previews/328/328653_4789698-hq.mp3), SHA-256 `75c6a4bab59614f75a536e6d6e366bf852ecebb304f11b21fb15eec244b716a1`. Збережено як `328653.mp3`. WAV Freesound віддає лише після входу в акаунт.
- **Що змінено:** вирізано фрагмент 5–17 с, перетворено на моно, 48 кГц і WAV. Запис і фрагмент вибрано до першого запуску шумозаглушення на ньому:

```powershell
ffmpeg -ss 5 -t 12 -i 328653.mp3 -map_metadata -1 -fflags +bitexact -flags:a +bitexact -ac 1 -ar 48000 -c:a pcm_s16le tests\fixtures\noise_keyboard_328653.wav
```

- **SHA-256:** `7e7445a771f836496a528db4e32d5351822f5cdefa6177b8461fd332e8cbb9b1`

## noise_fan_475334.wav

- **Що це:** вентилятор комп'ютера, 12 секунд, моно, 48 кГц, 16 біт.
- **Звідки:** «Ambience: Computer Fan», автор Sheyvan, [freesound.org/s/475334](https://freesound.org/s/475334/).
- **Ліцензія:** [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/), вказано на сторінці Freesound.
- **Оригінал:** [mp3 для прослуховування](https://cdn.freesound.org/previews/475/475334_3248005-hq.mp3), SHA-256 `5e3786326c85484e676ebbc3ee726955964f28b0dc886afe0aa5ea1bc8a2a3fa`. Збережено як `475334.mp3`. WAV Freesound віддає лише після входу в акаунт.
- **Що змінено:** вирізано фрагмент 5–17 с, перетворено на моно, 48 кГц і WAV. Запис і фрагмент вибрано до першого запуску шумозаглушення на ньому:

```powershell
ffmpeg -ss 5 -t 12 -i 475334.mp3 -map_metadata -1 -fflags +bitexact -flags:a +bitexact -ac 1 -ar 48000 -c:a pcm_s16le tests\fixtures\noise_fan_475334.wav
```

- **SHA-256:** `eae3e8ea3b9ae1610cd3a49baa2766807ec84cb6a17731e58fd6610a45206bd2`
