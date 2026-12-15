# Doğrulama kapsamı

## Rust uygulaması

`cargo test --locked` kuralları, yapılandırmayı, kaynak kapsamını ve CLI
iş akışlarını sınar. Standart koşuda 79 Rust testi, ayrı .NET koşusunda bir
Rust testi, ayrıca sekiz Python ölçüm testi ve iki Node adaptör testi geçti.
Karma test deposunda kaynak taraması, mimari kural, puan
ve JSON çıktısı sabitlenmiş TypeScript sürümüyle tüm alanlarda karşılaştırılır.
Yalnız süre ve sürüm alanları karşılaştırma dışında kalır.

CLI testleri, değişiklik kapsamını, CI çıkış kodlarını, SARIF konumlarını,
baseline eşleştirme ve temizlemeyi, dosyalara yazmayan önizlemeyi, seçili
dosyaları düzeltmeyi ve başarısız kontrolde geri almayı kapsar. MCP, Claude hook
kurulumu ve temizliği, ayrı Git worktree'de doğrulanan bir düzeltmenin sonradan
uygulanması ve izleme sürecinin Linux'ta durdurulması da test edilir. Onarım
sağlayıcısı ve Expo paket yöneticisi komutları testte kontrollü komutlarla
temsil edilir. Expo ve pnpm testleri başarısız kontrolden sonra manifest veya
çalışma alanı ayarının kilit dosyasıyla birlikte geri alındığını doğrular.

`cargo clippy --locked --all-targets -- -D warnings` ve
`cargo fmt --all -- --check` proje için statik doğrulamalardır.
`cargo +1.88.0 check --locked --all-targets` belirtilen en düşük Rust sürümünde derlemeyi
kontrol eder.

[İki Rust sürümünün karşılaştırması](results/2026-12-15-native.md) yerleşik
bulguların sırasını da doğrular. Ek olarak karma bir Git deposunda tam tarama,
`--changes --base HEAD` ve `--staged` için JSON ve SARIF raporları 1, 2, 4 ve
8 Rayon iş parçacığıyla kontrol edildi. Süreler çıkarıldığında raporlar, çıkış
kodları ve standart hata çıktıları `974b3c1` ile eşleşti.

## Karşılaştırılan ek senaryolar

- Sabitlenmiş orijinal aislop'un kendi paketi için Vitest 2.715 test geçirdi.
  15 test atlandı. Bu sayılar TypeScript deposunun testlerine aittir.
- Rust ve TypeScript çıktıları Go, Ruby, C/C++ ve PHP için gerçek Go 1.22.2,
  golangci-lint 1.64.8, RuboCop 1.39.0, clang-format ve clang-tidy 18.1.3,
  cppcheck 2.13.0 ve PHP CS Fixer 3.87.2 ile hazırlanan örneklerde eşleşti.
- İçe aktarılan JVM raporlarında dokuz senaryo eşleşti. Bozuk JSON örneğinde
  iki sürüm de hata bildirdi ve puan vermedi. Ayrıştırıcı hata metinleri farklıydı.
- JDK 21 ile derlenen Java örneğinde google-java-format, Checkstyle ve canlı
  SpotBugs çıktıları eşleşti. İki sürüm de 10 bulgu ve 41/100 üretti. Yönetilen
  google-java-format ile ayrı bir örnekte düzeltme uygulandı. Sonraki tarama
  biçimlendirme bulgusu vermedi.
- Paketlenmiş Python motoru kendi çalıştırılabilir dosyasıyla ayrıca kontrol
  edildi. Küçük Python örneğinde üç tanı ve 75/100 sonucu eşleşti.
- .NET 10 SDK ile seçili C# dosyasını düzeltme testi ayrıca çalıştırıldı.
  Roslynator 1.0.1 ve yönetilen NuGet analizcileriyle iki sürüm aynı iki tanıyı
  (`CS0219`, `IDISP001`) ve 85/100 puanı üretti.
- JetBrains ReSharper CLT 2026.3.1 ile C# incelemesinde `CheckNamespace` ve
  `NotAccessedVariable.Compiler` tanıları ve 85/100 puanı eşleşti.
- Scalafmt 3.11.5 ile Scala örneğinin biçimlendirme bulgusu ve 95/100 puanı
  eşleşti. Rust sürümünün uyguladığı düzenleme `scalafmt --test` kontrolünü geçti.
- VS Code adaptörü TypeScript ile derlendi. Beş JS çatı adaptörünün komut
  aktarımı ve hata davranışı test edildi.
- pre-commit manifesti `pre-commit validate-manifest` ile denetlendi.

[GitHub depo ölçümleri](README.md) tarama, JSON raporu ve puanlama için ayrı
olarak alınır. Ek CLI ve dil aracı testleri sonuç sürelerine dahil edilmez.
Doğrulamalar Linux'ta çalıştırıldı. OWASP Dependency-Check için araç kurulumu,
sürüm komutu ve çevrimdışı rapor içe aktarımı doğrulandı. Canlı veri indirme
akışı doğrulama kapsamı dışında kaldı.
