# Тестові записи

Обидва файли у суспільному надбанні або під CC0, тому їх можна зберігати в репозиторії. Записи Романа сюди не додаємо.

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
