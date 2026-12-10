# Tarama performansı karşılaştırması

Karşılaştırma ayrı süreçlerde aynı kaynak dosyalarını tarar, kalite puanını hesaplar ve JSON
raporunu üretir. Ölçüm, komutun başlatılmasından çıkışına kadar geçen duvar saati süresini
kapsar. İndirme, derleme, ortam hazırlığı ve çıktıların karşılaştırılması ölçümün dışındadır.
Her uygulama için varsayılan olarak iki ısınma ve yedi ölçüm alınır. Çalıştırma sırası
dönüşümlüdür. Sonuçta medyan, minimum, maksimum ve ham ölçümler saklanır.

[Son derlemenin sonuçları](results/2026-12-07-final.md) ve
[örnek süreler ile ikili dosya özeti](results/2026-12-07-final.json) kaydedildi.

## Çalıştırma

Python 3.12+, Node.js 22.18+, pnpm, Git ve Rust araç zinciri gerekir. Genişletilmiş
profildeki Python taraması için `uv`, Ruff'ın sabit sürümünü yalıtılmış bir ortama kurar.

```bash
cargo build --locked --release
python3 benchmarks/run.py
```

Komut orijinal aislop'un `8b057f5a577a66e4a913ba572f22f723b5a8a784` commit'ini
ayrı bir dizinde, upstream kilit dosyasından derler. Kardeş `aislop/` deposu varsa
Git nesnelerini oradan alır. Varsayılan çalışma alanı `benchmarks/.work/`.
Her çalıştırma zaman damgalı bir alt klasöre `results.md`, `results.json` ve
tarama başına örnek ham raporlar yazar. Her örneğin kaynak dosyaları taramadan önce
ve sonra özetlenerek taramanın bunları değiştirmediği doğrulanır.

```bash
python3 benchmarks/run.py --project click --profile core
python3 benchmarks/run.py --original-only
python3 benchmarks/run.py --require-parity
python3 benchmarks/verify_fixture.py --native target/release/slopdetector
```

## Örnek projeler

[projects.json](projects.json) her deponun sürüm etiketini, sabit commit'ini ve o
commit'te denetlenen lisans dosyasını içerir. Kaynak arşivleri iki uygulamaya aynı
dosya yollarıyla verilir. Örneklerin bağımlılıkları kurulmaz ve kendi test
komutları çalıştırılmaz.

| Proje | Dil | Lisans |
|---|---|---|
| [clsx](https://github.com/lukeed/clsx) | JavaScript | MIT |
| [ky](https://github.com/sindresorhus/ky) | TypeScript | MIT |
| [Click](https://github.com/pallets/click) | Python | BSD-3-Clause |
| [ripgrep](https://github.com/BurntSushi/ripgrep) | Rust | MIT veya Unlicense |
| [Undici](https://github.com/nodejs/undici) | JavaScript | MIT |

## Profiller ve eşleşme

- **Core**, kod kalitesi ve AI Slop motorlarını etkinleştirir.
- **Extended** yerel biçimlendirme, lint ve güvenlik taramasını açar. Orijinal
  kilit dosyasındaki Oxlint ve Biome sürümleri ile sabit Ruff sürümü kullanılır.
  Ripgrep yalnız Core'da yer alır. Clippy, projenin derleme betiklerini
  çalıştırabildiği için bu örnekte dış araç profili uygulanmaz.
- İki profilde de aynı dosya uzantısı filtreleri kullanılır. Ağ üzerinden yapılan
  bağımlılık denetimleri, Knip, telemetri, güncelleme sorguları ve geçmiş yazımı
  kapalıdır. Dış araçlar için ayrılan Rayon iş parçacığı sınırı sonuçta kaydedilir.

**Eş davranış hız oranı** yalnızca çıkış kodu, tarama kapsamı, puan, özet, motor
durumları ve bulgu listesi eşleştiğinde hesaplanır. Bulgu karşılaştırması göreli
yol, motor, kural, önem, satır, sütun, mesaj, otomatik düzeltilebilirlik,
bulgu sınıflandırması ve tekrar sayısını kapsar. İki uygulamanın tekrarlanan çıktıları
kararlı olmalı ve gerekli araçları çalıştırabilmelidir. Çıktı farklıysa ham
süreler, puanlar ve farklar yine görünür. Bu süreler aynı işi ne kadar hızlı
yaptıklarını gösteren bir oran oluşturmaz.

[Karşılaştırma örneği](fixtures/golden/) Python ve TypeScript kurallarını,
karmaşıklık, özel mimari kuralı ve rapor şemasını birlikte sınar.
[Beklenen çıktı](fixtures/golden-expected.json) sabit orijinal sürümden
üretilmiştir. Doğrulayıcı raporu karşılaştırmadan önce sürüm ve süre
alanlarını çıkarır.
