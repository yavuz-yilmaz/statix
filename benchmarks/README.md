# Tarama performansı karşılaştırması

[Statix ve SonarQube doğruluk deneyi](SONAR.md) 200 kontrollü çift, 400 biçim
değişikliği ve 100 değiştirilmemiş fonksiyon için ayrı sonuçlar sunar.
Deneyin betiği `compare_sonar.py` kaynak kodu çalıştırmadan etiketleri belirler.

Karşılaştırma ayrı süreçlerde aynı kaynak dosyalarını tarar, kalite puanını hesaplar ve JSON
raporunu üretir. Ölçüm, komutun başlatılmasından çıkışına kadar geçen duvar saati süresini
kapsar. İndirme, derleme, ortam hazırlığı ve çıktıların karşılaştırılması ölçümün dışındadır.
Her uygulama için varsayılan olarak iki ısınma ve yedi ölçüm alınır. Çalıştırma sırası
dönüşümlüdür. Her iki karşılaştırma da medyanı ve ham ölçümleri kaydeder.

## İki statix derlemesini karşılaştırma

[15 Aralık raporu](results/2026-12-15-native.md) ve
[ham ölçümler](results/2026-12-15-native.json) önceki statix derlemesiyle aynı dosyaları
tarayan yeni derlemenin sürelerini gösterir. Beş gerçek proje ve beş yapay stres
örneği ayrı değerlendirilir.

Depo kökünden her iki sürümü aynı Rust araç zinciriyle derleyin.

```bash
old=$(mktemp -d)
git archive 974b3c1 | tar -x -C "$old"
cargo build --manifest-path "$old/Cargo.toml" --locked --release --target-dir "$old/target"
cargo build --locked --release
python3 benchmarks/compare_native.py \
  --before "$old/target/release/slopdetector" \
  --profile core --profile extended --profile stress \
  --output /tmp/native-results.json
```

Betik Python 3.12+ kullanır. Varsayılan profiller `core` ve `stress`.
Yalnız `--profile stress` ile derlenmiş iki sürümü çevrimdışı ölçebilirsiniz.
`core` ilk çalışmada sabit Git sürümlerini indirir. `extended` için aşağıdaki
Node.js, pnpm ve Ruff ortamı da gerekir. `--after` ile yeni sürümün yolu,
`--warmups` ve `--runs` ile tekrar sayıları seçilebilir.

Her çalıştırmada çıkış kodu, standart hata çıktısı ve JSON raporu karşılaştırılır.
Süre alanları atlanır. Oxlint aynı derlemede bile farklı dosya sıraları üretebildiği
için yalnız `lint` bulguları kendi aralarında sıralanır. Yerleşik bulguların
sırası, tüm bulguların içerikleri ve tekrar sayıları korunur. Fark varsa, gereken
motorlardan biri çalışmazsa veya taranan dosyaların SHA-256 özeti değişirse
betik hata vererek durur.

## Aislop ve statix karşılaştırması

[7 Aralık raporu](results/2026-12-07-final.md) ve
[ham ölçümler](results/2026-12-07-final.json) aynı projelerdeki Aislop ve
statix taramalarını karşılaştırır.

Python 3.12+, Node.js 22.18+, pnpm, Git ve Rust araç zinciri gerekir. Genişletilmiş
profildeki Python taraması için `uv`, Ruff'ın sabit sürümünü yalıtılmış bir ortama kurar.

```bash
cargo build --locked --release
python3 benchmarks/run.py
```

Komut Aislop'un `8b057f5a577a66e4a913ba572f22f723b5a8a784` commit'ini
ayrı bir dizinde, o commit'in kilit dosyasını kullanarak derler. Kardeş `aislop/` deposu varsa
Git nesnelerini oradan alır. Varsayılan çalışma alanı `benchmarks/.work/`.
Her çalıştırma zaman damgalı bir alt klasöre `results.md`, `results.json` ve
tarama başına örnek ham raporlar yazar. Her örneğin kaynak dosyaları taramadan önce
ve sonra özetlenerek taramanın bunları değiştirmediği doğrulanır.

```bash
python3 benchmarks/run.py --project click --profile core
python3 benchmarks/run.py --original-only
python3 benchmarks/run.py --require-parity
python3 benchmarks/verify_fixture.py --native target/release/statix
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
- **Extended** yerel biçimlendirme, lint ve güvenlik taramasını açar. Aislop'un
  kilit dosyasındaki Oxlint ve Biome sürümleri ile sabit Ruff sürümü kullanılır.
  Ripgrep yalnız Core'da yer alır. Clippy, projenin derleme betiklerini
  çalıştırabildiği için bu örnekte dış araç profili uygulanmaz.
- İki profilde de aynı dosya uzantısı filtreleri kullanılır. Ağ üzerinden yapılan
  bağımlılık denetimleri, Knip, telemetri, güncelleme sorguları ve geçmiş yazımı
  kapalıdır. Dış araçlar için ayrılan Rayon iş parçacığı sınırı sonuçta kaydedilir.

Aislop ile karşılaştırmada **eş davranış hız oranı** yalnızca çıkış
kodu, tarama kapsamı, puan, özet, motor
durumları ve bulgu listesi eşleştiğinde hesaplanır. Bulgu karşılaştırması göreli
yol, motor, kural, önem, satır, sütun, mesaj, otomatik düzeltilebilirlik,
bulgu sınıflandırması ve tekrar sayısını kapsar. İki uygulamanın tekrarlanan çıktıları
kararlı olmalı ve gerekli araçları çalıştırabilmelidir. Çıktı farklıysa ham
süreler, puanlar ve farklar yine görünür. Bu süreler aynı işi ne kadar hızlı
yaptıklarını gösteren bir oran oluşturmaz.

[Karşılaştırma örneği](fixtures/golden/) Python ve TypeScript kurallarını,
karmaşıklık, özel mimari kuralı ve rapor şemasını birlikte sınar.
[Beklenen çıktı](fixtures/golden-expected.json) sabit Aislop sürümünden
üretilmiştir. Doğrulayıcı raporu karşılaştırmadan önce sürüm ve süre
alanlarını çıkarır.
