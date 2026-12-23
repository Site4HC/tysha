# Тиша (Tysha)

Безкоштовна програма для Windows, яка прибирає шум з мікрофона в реальному часі: клавіатуру, вентилятор, вулицю, собаку.

> **Статус: у розробці.** Користуватися ще не можна.

## Як це працюватиме

```
мікрофон -> Тиша (нейромережа DeepFilterNet3) -> CABLE Input -> Discord, Zoom та інші
```

Щоб передати чистий звук іншим програмам, потрібен безкоштовний віртуальний кабель VB-Cable. Його встановлюють окремо з [vb-audio.com](https://vb-audio.com/Cable/). У Discord чи Zoom мікрофоном обирають «CABLE Output».

Звук обробляється лише на вашому комп'ютері.

## Збірка

Потрібні [Rust](https://rustup.rs) і Visual Studio Build Tools з компонентами C++.

```powershell
cargo build --release
```

Готовий файл: `target\release\Tysha.exe`.

## Ліцензія

[MIT](LICENSE)
