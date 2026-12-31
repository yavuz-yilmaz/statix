# Statix

`statix`, Rust ile geliştirilen bir statik analiz ve kod kalitesi aracıdır.
Kaynak dosyalarında karmaşıklığı, AI üretimi kodda sık görülen sorunları, mimari
kural ihlallerini ve güvenlik bulgularını saptar. Bulguları kural ve satır
bilgisiyle raporlar, kod kalitesini 0–100 arasında puanlar ve desteklenen mekanik
düzeltmeleri uygular. Tarama sonuçları CI kalite kapısında kullanılabilir.

## Kurulum ve kullanım

Rust 1.88 veya üstü ve Git ile derlenir.

```bash
cargo build --locked --release
./target/release/statix scan /proje
./target/release/statix scan /proje --json
./target/release/statix scan /proje --changes --base origin/main
./target/release/statix ci /proje --sarif
```

`cargo install --locked --path .` ikili dosyayı Cargo'nun bin dizinine kurar.
`scan --explain-scope --json` dosya seçimini gösterir. `doctor` etkin motorlarla
ilgili yerel araçları listeler. Varsayılan rapor terminal çıktısıdır.

| Komut | Kullanıcı veri dizinine kurulan araçlar | Kurulum gereksinimi |
|---|---|---|
| `statix tools` | Biome, Oxlint, Knip, TypeScript, Expo Doctor ve paketlenmiş Python motoru | npm |
| `statix tools --go` | golangci-lint | curl, tar (Windows'ta JDK jar) |
| `statix tools --java` | google-java-format, PMD ve Checkstyle | curl ve JDK 21+ |
| `statix tools --jvm-security` | SpotBugs, Find Security Bugs ve OWASP Dependency-Check | curl ve JDK 21+ |
| `statix tools --dotnet` | AsyncFixer, Meziantou.Analyzer ve IDisposableAnalyzers | curl ve JDK jar |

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
| Mimari | Açıldığında `.statix/rules.yml` içindeki import ve yol kurallarını uygular. |
| Güvenlik | Gömülü gizli değerleri ve riskli kod kalıplarını işaretler, yapılandırılmış bağımlılık denetimlerini raporlar. |

Yerleşik kod kalitesi ve örüntü kontrolleri Rust ikili dosyasında çalışır. İsteğe
bağlı dil araçları mutlak bir `STATIX_TOOL_DIR` yolundan, yönetilen araç
kurulumundan veya güvenilen `PATH` dizinlerinden bulunur. Kod biçimlendirme, lint ve bağımlılık
denetiminin kapsamı yüklü araçlara ve proje yapılandırmasına bağlıdır.
`lint.ruff: project` proje için seçilen Ruff sürümünü gerektirir. Canlı JVM,
C/C++, Go ve .NET kontrolleri için ilgili derleyici ve lint araçları ayrıca kurulur. Knip ve
TypeScript derleyicisi gibi dış araçlar kendi çalışma zamanlarını kullanabilir.
`statix tools`, paketlenmiş Python denetimleri için harici `aislop-python`
motorunu kurar.

`statix init` yapılandırmayı `.statix/config.yml` dosyasına yazar.
Dosya ve satır istisnaları için `.statixignore` ve `statix-ignore` kullanılır.
Yalnızca yerleşik kalite taraması için [çekirdek profil](benchmarks/profiles/core.yml) kullanılabilir.
Tarama ve sabit otomatik düzeltme kuralları model çağrısı yapmadan çalışır.
`statix` kullanım telemetrisi toplamaz. `update`, `statix` kaynak
deposunun GitHub uzak adresindeki sürüm etiketlerini sorgular.

Önceki `slopdetector` sürümünden geçerken komutlarda `statix` kullanın.
`.slopdetector`, `.slopdetectorignore` ve `slopdetector-ignore` desteklenir.
Eski yapılandırmalar için `.aislop` dizini, `.aislopignore` dosyası ve
`aislop-ignore` yorumları da desteklenir.

### Kurallar

`statix rules` yerleşik kuralları ve proje mimari kurallarını listeler.
Bir kuralı kimliğiyle bulmak ve puan etkisini görmek için
`statix rules --search ai-slop/unused-import --json` çalıştırın.

### Düzeltme ve entegrasyon

- `fix --dry-run` önerilen mekanik değişiklikleri gösterir. `fix --safe` güvenli
  düzenlemeleri uygular. `fix --check "cargo test"` düzenlemelerin ardından seçilen
  komutu çalıştırır ve başarısız olursa uyguladığı dosya değişikliklerini geri alır.
- `baseline write` mevcut bulguları bir CI başlangıç dosyasına kaydeder.
  `baseline prune` artık geçerli olmayan girdileri kaldırır. Başlangıç dosyasını
  kalite kapısına bağlamak için `ci.baseline: .statix/ci-baseline.json` ayarlanır.
- `agent plan`, `agent`, `agent show` ve `agent apply` yerel sağlayıcıyla Git
  worktree içinde düzeltme ve inceleme akışını yürütür. `agent monitor` Git
  değişikliklerini izler. Arka plan sürecini doğrulama ve durdurma Linux'ta
  kullanılabilir.
- `hook install --claude --dry-run` asistan ayarlarına yapılacak eklemeleri gösterir.
  `statix mcp` tarama ve düzeltme araçlarını MCP üzerinden sunar.
- [VS Code eklentisi](editors/vscode/README.md) ve
  [JS çatı adaptörleri](editors/frameworks/) kendi konak ortamlarından
  `statix` komutunu çağırır. [GitHub Action](action.yml) `statix` aracını
  derler ve CI kalite kapısını çalıştırır.
- [pre-commit kancası](.pre-commit-hooks.yaml) commit için seçilmiş dosyaları tarar.

## Doğrulama ve süre ölçümü

[SonarQube ile doğruluk deneyinde](benchmarks/SONAR.md) Statix 200 çiftin
196’sını, SonarQube 200’ünü doğru ayırdı. Değiştirilmemiş 100 fonksiyonda
iki hata yakalama kuralı için sırasıyla 98 ve 99 doğru karar ölçüldü.
[12 slaytlık sunum](docs/Statix-12.pdf) ([PowerPoint](docs/Statix-12.pptx)) ve
[ölçüm sonuçları](benchmarks/results/2026-12-24-sonar/summary.json)
deneyin kapsamını ve biçim değişikliğinin etkisini gösteriyor.

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/verify_fixture.py --native target/release/statix
```

15 Aralık 2026 tarihli [önceki sürümün performans raporu](benchmarks/results/2026-12-15-native.md)
iki derlemeyi dokuz gerçek proje senaryosu ve beş yapay stres testi üzerinden
karşılaştırır. [Ham ölçümler](benchmarks/results/2026-12-15-native.json) her iki
derlemenin sürelerini içerir.

[Ölçüm yöntemi](benchmarks/README.md) sabit commit'leri ve rapor eşitliği
kontrollerini, [doğrulama kapsamı](benchmarks/VALIDATION.md) ise ek testleri
ve kontrol edilen harici araçları açıklar.

## Lisans

Proje MIT lisansıyla yayımlanır. [Lisans](LICENSE)

Projede Kenny Olawuwo ve katkıda bulunanların Aislop projesinden alınan kaynaklar
ve kural metaverisi kullanılır. [Aislop](https://github.com/scanaislop/aislop)
