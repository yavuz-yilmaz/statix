# slopdetector

[aislop](https://github.com/scanaislop/aislop)'un Rust portu. Kaynak dosyaları tarar,
bulguları kurala ve satıra bağlar, kod kalitesini 0–100 arasında puanlar. Orijinal
karşılaştırma sürümü `8b057f5a577a66e4a913ba572f22f723b5a8a784` (`0.24.0`).

## Kurulum ve kullanım

Rust 1.88 veya üstü ve Git ile derlenir.

```bash
cargo build --locked --release
./target/release/slopdetector scan /proje
./target/release/slopdetector scan /proje --json
./target/release/slopdetector scan /proje --changes --base origin/main
./target/release/slopdetector ci /proje --sarif
```

`cargo install --locked --path .` ikili dosyayı Cargo'nun bin dizinine kurar.
`scan --explain-scope --json` dosya seçimini gösterir. `doctor` etkin motorlarla
ilgili yerel araçları listeler. Varsayılan rapor terminal çıktısıdır.

| Komut | Kullanıcı veri dizinine kurulan araçlar | Kurulum gereksinimi |
|---|---|---|
| `slopdetector tools` | Biome, Oxlint, Knip, TypeScript, Expo Doctor ve paketlenmiş Python motoru | npm |
| `slopdetector tools --go` | golangci-lint | curl, tar (Windows'ta JDK jar) |
| `slopdetector tools --java` | google-java-format, PMD ve Checkstyle | curl ve JDK 21+ |
| `slopdetector tools --jvm-security` | SpotBugs, Find Security Bugs ve OWASP Dependency-Check | curl ve JDK 21+ |
| `slopdetector tools --dotnet` | AsyncFixer, Meziantou.Analyzer ve IDisposableAnalyzers | curl ve JDK jar |

C# proje analizi için ayrıca .NET SDK ve Roslynator kurulur. `lint.csharp.projectEvaluation`
bu analizi etkinleştirir. JVM güvenlik motoru önceden üretilmiş raporları okuyabilir.
Kurulu araçları çalıştırmak için `security.jvm` ayarına ek olarak taramada
`--jvm-security` kullanılır.

### Analiz motorları

| Motor | İşlev |
|---|---|
| Biçimlendirme ve lint | Uygun olduğunda Biome, Oxlint, Ruff ve dilin kendi araçlarıyla dosyaları kontrol eder. |
| Kod kalitesi | Fonksiyon boyutu, iç içe dallanma, parametre sayısı ve tekrar eden kodu ölçer. |
| AI Slop | Yutulan hatalar, gereksiz yorumlar, kullanılmayan import ve daima geçen testler gibi örüntüleri bulur. |
| Mimari | Açıldığında `.slopdetector/rules.yml` içindeki import ve yol kurallarını uygular. |
| Güvenlik | Gömülü gizli değerleri ve riskli kod kalıplarını işaretler, yapılandırılmış bağımlılık denetimlerini raporlar. |

Yerleşik kod kalitesi ve örüntü kontrolleri Rust ikili dosyasında çalışır. İsteğe
bağlı dil araçları mutlak bir `SLOPDETECTOR_TOOL_DIR` yolundan, yönetilen araç
kurulumundan veya güvenilen `PATH` dizinlerinden bulunur. Kod biçimlendirme, lint ve bağımlılık
denetiminin kapsamı yüklü araçlara ve proje yapılandırmasına bağlıdır.
`lint.ruff: project` proje için seçilen Ruff sürümünü gerektirir. Canlı JVM,
C/C++, Go ve .NET kontrolleri için ilgili derleyici ve lint araçları ayrıca kurulur. Knip ve
TypeScript derleyicisi gibi dış araçlar kendi çalışma zamanlarını kullanabilir.

`slopdetector init` yapılandırmayı `.slopdetector/config.yml` dosyasına yazar.
Dosya ve satır istisnaları için `.slopdetectorignore` ve `slopdetector-ignore` kullanılır.
Mevcut `.aislop` yapılandırmaları, `.aislopignore` dosyaları ve `aislop-ignore` yorumları da desteklenir.
Yalnızca yerleşik kalite taraması için [çekirdek profil](benchmarks/profiles/core.yml) kullanılabilir.
Tarama ve sabit otomatik düzeltme kuralları model çağrısı yapmadan çalışır.
Rust sürümü kullanım telemetrisi toplamaz. `update` bir GitHub Git uzak adresi
olan Rust kaynak deposunda sürüm etiketlerini sorgular.

### Düzeltme ve entegrasyon

- `fix --dry-run` önerilen mekanik değişiklikleri gösterir. `fix --safe` güvenli
  düzenlemeleri uygular. `fix --check "cargo test"` düzenlemelerin ardından seçilen
  komutu çalıştırır ve başarısız olursa uyguladığı dosya değişikliklerini geri alır.
- `baseline write` mevcut bulguları bir CI başlangıç dosyasına kaydeder.
  `baseline prune` artık geçerli olmayan girdileri kaldırır. Başlangıç dosyasını
  kalite kapısına bağlamak için `ci.baseline: .slopdetector/ci-baseline.json` ayarlanır.
- `agent plan`, `agent`, `agent show` ve `agent apply` yerel sağlayıcıyla Git
  worktree içinde düzeltme ve inceleme akışını yürütür. `agent monitor` Git
  değişikliklerini izler. Arka plan sürecini doğrulama ve durdurma Linux'ta
  kullanılabilir.
- `hook install --claude --dry-run` asistan ayarlarına yapılacak eklemeleri gösterir.
  `slopdetector mcp` tarama ve düzeltme araçlarını MCP üzerinden sunar.
- [VS Code eklentisi](editors/vscode/README.md) ve
  [JS çatı adaptörleri](editors/frameworks/) kendi konak ortamlarından Rust ikili
  dosyasını çağırır. [GitHub Action](action.yml) Rust sürümünü derleyip çalıştırır.
- [pre-commit kancası](.pre-commit-hooks.yaml) commit için seçilmiş dosyaları tarar.

## Doğrulama ve süre ölçümü

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/verify_fixture.py --native target/release/slopdetector
python3 benchmarks/run.py
```

15 Aralık 2026 tarihli [Rust performans raporu](benchmarks/results/2026-12-15-native.md)
önceki Rust sürümüyle yapılan dokuz gerçek proje taramasını ve beş yapay stres
testini ayrı gösterir. [Ham ölçümler](benchmarks/results/2026-12-15-native.json)
her iki derlemenin sürelerini içerir.

7 Aralık 2026 tarihli [TypeScript ve Rust karşılaştırması](benchmarks/results/2026-12-07-final.md) ve
[JSON ölçüm kaydı](benchmarks/results/2026-12-07-final.json) beş GitHub projesini
kapsar. Süreler, taramayı başlatan komuttan JSON raporunu üretip kapanana kadar
ölçülür.

[Ölçüm yöntemi](benchmarks/README.md) sabit commit'leri ve rapor eşitliği
kontrollerini, [doğrulama kapsamı](benchmarks/VALIDATION.md) ise ek testleri
ve kontrol edilen harici araçları açıklar.

## Lisans

[MIT](LICENSE). Orijinal aislop ve kural metaverisi Kenny Olawuwo ve katkıda
bulunanlardan gelir.
