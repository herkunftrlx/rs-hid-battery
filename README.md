# rs-hid-battery

[![Rust](https://img.shields.io/badge/Dil-%25100_Saf_Rust_(2024)-orange?logo=rust)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows_10%2F11_x64-0078D6?logo=windows)](https://github.com/herkunftrlx/rs-hid-battery)
[![Dependencies](https://img.shields.io/badge/Bağımlılık-1_Crate_(windows)-blueviolet)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/Lisans-MIT-blue.svg)](LICENSE)

> **English overview:** Portable pure-Rust console HUD for Bluetooth wireless peripheral battery levels — zero vendor companion suites, only `windows 0.62.2` (+ its transitive companion crate `windows-collections 0.3.2` for `IIterable<HSTRING>`). Reads BLE GATT Battery Service (`0x180F` / `0x2A19`) and classic Bluetooth PnP battery property (`{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2`), merges devices preferring GATT, estimates remaining runtime via least-squares burn rate, triggers hysteresis-guarded low-battery alerts (`MessageBeep`), and optionally logs CSV history beside the executable.

Üretici yazılımları (Logitech G HUB, Armoury Crate vb.) kurmadan eşleştirilmiş Bluetooth fare, kulaklık ve klavyelerin pil yüzdesini doğrudan Windows API'leri üzerinden izleyen saf Rust **konsol pil HUD** aracı.

Kurulum gerektirmez, kayıt defterine yazmaz, arka plan servisi bırakmaz ve yalnızca `windows 0.62.2` (+ aynı ailenin geçişli alt paketi `windows-collections 0.3.2`) ile çalışır.

---

## Özellikler

- **Çift Kaynaklı Bluetooth Pil Okuma:**
  - **BLE GATT Pil Servisi (`0x180F` / `0x2A19`):** `GattDeviceService::FromIdAsync` → `GetCharacteristicsForUuidAsync` → `ReadValueWithCacheModeAsync(Uncached)`.
  - **Klasik Bluetooth HFP/PnP Pil Özelliği:** `DeviceInformationKind::Device` (`BTHENUM\` / `BTHLE\`) altındaki `BthHFEnum` düğümlerinden `"{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2"` pil yüzdesi okunur ve `ContainerId` üzerinden canlı bağlantı durumuyla (`{83DA6326-97A6-4088-9453-A1923F573B29} 15`) eşleştirilir.
  - Varsayılan `list` ve `watch` yalnızca **bağlı** cihazları gösterir; `list --all` bağlantı kesilmiş cihazların Windows önbelleğindeki son pil değerlerini de `cached` etiketiyle listeler.
  - Aynı normalize ada sahip cihazlar birleştirilir ve çakışmada **GATT** değeri tercih edilir. Tekil cihaz hataları uyarı olarak yazdırılır, tarama yarıda kesilmez.
- **Kalan Süre (ETA) ve Şarj Tespiti:**
  - `watch` modunda en az `600 sn` aralığa yayılan `≥ 3` örnek toplandığında en küçük kareler eğimiyle kalan süre (`13h 00m` gibi) hesaplanır; pozitif eğim `charging` olarak gösterilir.
- **Histerezisli Düşük Pil Uyarısı:**
  - Pil `≤ --low` seviyesine indiğinde uyarı yazdırır ve `MessageBeep` çalar. Tekrar uyarı vermeden önce `≥ low + 5` seviyesine yükselmesini bekler.
- **İsteğe Bağlı CSV Günlüğü:**
  - `--log` verildiğinde `.exe`'nin yanındaki `hid-battery-log.csv` dosyasına `timestamp,name,source,level` satırları eklenir.

---

## Komut Satırı (CLI) Kullanımı

| Komut | Açıklama |
| :--- | :--- |
| `hid-battery list [--all]` | Bağlı Bluetooth cihazlarının pilini listeler (`--all` önbellekteki eşleşmiş cihazları da gösterir) |
| `hid-battery watch [--interval <sn>] [--low <%>] [--log]` | Tabloyu belirtilen aralıkla yeniler (varsayılan: `60 sn`, `--low 20`), ETA gösterir ve düşük pil uyarısı verir |
| `hid-battery help` | Kullanım özetini gösterir |

---

## Mimari Özeti

```text
CLI (src/main.rs) — parse_args (src/lib.rs)
  ├── BLE GATT (0x180F / 0x2A19) ── DeviceInformation + GattDeviceService (Uncached)
  └── Bluetooth HFP/PnP ({104EA319-...} 2) ── DeviceInformationKind::Device + ContainerId bağlantı filtresi
                         │
              merge (GATT öncelikli)
                         │
     list: tablo   |   watch: BurnRate (OLS ETA) + LowAlarm (histerezis) + CSV (--log)
```

---

## Bilinen Sınırlamalar

- **Tescilli 2.4 GHz dongle protokolleri henüz desteklenmemektedir** (ör. Logitech HID++, Razer, Corsair özel USB alıcıları). Bunlar yalnızca standart Windows Bluetooth yığını üzerinden pil bildiren cihazlardan ayrı olduğu için yol haritasındadır.
- Bazı Bluetooth cihazları uyku modundayken GATT okuma hatası verebilir; bu cihazlar uyarı ile atlanır.
- Klasik Bluetooth cihazlarda pil yüzdesinin raporlanması Windows sürücüsüne ve cihazın HFP/PnP desteğine bağlıdır.

---

## Kurulum ve Derleme

Gereksinimler: [Rust & Cargo](https://rustup.rs/) ve Windows 10 / 11 x64.

```powershell
git clone https://github.com/herkunftrlx/rs-hid-battery.git
cd rs-hid-battery
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
```

---

## Lisans

Bu proje [MIT Lisansı](LICENSE) ile lisanslanmıştır.
