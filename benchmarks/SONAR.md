# Statix ve SonarQube doğruluk deneyi

24 Aralık 2026 tarihinde aynı VDS’teki iki araçla 200 fonksiyonun sorunlu ve kontrol
sürümlerini taradık. **Statix 196, SonarQube 200 çifti doğru ayırdı.** Bir çiftin
başarılı sayılması için aynı aracın yalnızca sorunlu sürümde, belirlenen kural ve
satır aralığında uyarı vermesi gerekiyor.

[Grafikli rapor](results/2026-12-24-sonar/report.html) ·
[Ölçümler](results/2026-12-24-sonar/metrics.csv) ·
[900 sürümün kararları](results/2026-12-24-sonar/cases.csv) ·
[Ortam ve tarama kayıtları](results/2026-12-24-sonar/summary.json)

## 200 fonksiyonun analizi ne kadar sürdü?

Sunum için yalnızca 200 çiftin özgün sürümlerini kapsayan ayrı bir ölçüm yaptık.
Her turda iki araç da aynı A ve B gruplarını taradı. Her grupta 100 sorunlu
ve 100 kontrol dosyası vardı. Bir tur için iki taramanın sürelerini topladık.
Bir ısınma turunun ardından altı tur ölçtük. Her grupta ilk çalışan aracı
turlar arasında değiştirdik. İki araç da her turda 400 dosyanın tamamını
analiz etti. Statix her turda 196, SonarQube 200 çifti doğru ayırdı.

| 400 dosya, altı tur | Statix | SonarQube |
|---|---:|---:|
| Medyan analiz süresi | **0,163 sn** | **93,390 sn** |
| En kısa tur | 0,141 sn | 86,610 sn |
| En uzun tur | 0,221 sn | 108,220 sn |

[Ham süreler](results/2026-12-24-sonar/paired/timings.csv) ·
[Dosya kararları](results/2026-12-24-sonar/paired/decisions.csv) ·
[Tur sonuçları](results/2026-12-24-sonar/paired/summary.json) ·
[Ortam ve profiller](results/2026-12-24-sonar/paired/environment.json)

CSV’de `repeat=0` ısınma turudur. `cli_seconds` komutun bitişine,
`seconds` analizin tamamlanmasına, `collected_seconds` ise sonuçların okunup
doğrulanmasına kadar geçen süredir. Sunumda `seconds` değerlerini kullandık.
Statix komutu JSON çıktısını doğrudan verir. SonarQube’da sunucu işleminin
tamamlandığını 0,5 saniye aralıklarla kontrol ettik. Derleme, sunucu kurulumu,
girdi hazırlığı ve sonuçları API’den alma süresi ana ölçümün dışında kaldı.

Statix’te kod kalitesi ve AI Slop motorları çalıştı. SonarQube’da JavaScript
için 425, Python için 409 kural etkindi. Süreler bu profillere ve makineye
özgüdür. Doğruluk puanı yalnızca dört ortak senaryoyu kapsar.

## Ne bulduk?

| Ortak davranış | Statix | SonarQube | Statix kuralı | SonarQube kuralı |
|---|---:|---:|---|---|
| Python, dönüşten sonraki çağrı | 47/50 | 50/50 | `ai-slop/unreachable-code` | `python:S1763` |
| JavaScript, dönüşten sonraki çağrı | 50/50 | 50/50 | `ai-slop/unreachable-code` | `javascript:S1763` |
| Python, türsüz hata yakalama | 50/50 | 50/50 | `ai-slop/python-bare-except` | `python:S5754` |
| JavaScript, yalnızca aynı hatayı yeniden fırlatma | 49/50 | 50/50 | `ai-slop/redundant-try-catch` | `javascript:S2737` |

Statix 200 sorundan 197’sini yakaladı. 200 kontrolün birinde hedef uyarıyı verdi.
Çift bazında 196 başarı elde etti. SonarQube 200 sorunun tamamını buldu ve
kontrollerde hedef uyarı vermedi.

Üç tekrarda da iki araç 900 sürümün tamamını analiz etti. Her araç 900
sürümün her birinde kendi hedef kararını korudu. 30 ana taramanın toplam
ölçüm süresi 11 dakika 31 saniyeydi. Süreye veri hazırlığı, kurulum, dört
deneme taraması ve sonuçların API üzerinden çekilmesi dahil değil.

| İlk tarama, 400 sürüm | Statix | SonarQube |
|---|---:|---:|
| Duyarlılık | %98,50 | %100 |
| Kesinlik | %99,49 | %100 |
| F1 | %98,99 | %100 |
| Yanlış pozitif oranı | %0,50 | %0 |

**Kural farkı.** JavaScript etiketi yalnızca `catch (e) { throw e; }` biçimini hedefliyor.
`78a0e4876117fd35` numaralı çiftin kontrolünde `return Promise.reject(e)` var.
Statix bunu da uyarı kapsamına alıyor. Bu yüzden tek yanlış pozitif, deneyin dar
tanımına göre sayıldı. Sonucu gördükten sonra hiçbir örneği değiştirmedik.
Bu çifti ayrı tutarsak geriye kalan 199 çiftte sonuçlar 196 ve 199 olur.

**Biçim.** 170 sürüme boş satır, 150 sürüme yorum ekledik ve 80 sürümün
girintisini değiştirdik. İki araç da 400 kararın tamamını korudu.
Statix biçim değişikliğinden sonra da 196, SonarQube 200 çifti doğru ayırdı.
[Önceki deneyde](results/2026-12-23-sonar/metrics.csv) JavaScript’te erişilemeyen
kod kuralının sonucu 24/50’den 6/50’ye düşmüştü. [AST denetimi](../src/engines/ai_slop/js_ast.rs)
ile iki sonuç da 50/50 oldu. Yeni ölçümde aynı veri setini ve kural profillerini kullandık.

**Süre.** Toplam 900 sürüm içeren beş grubun toplam tarama süresinin üç turdaki medyanı
Statix için 0,397 saniye, SonarQube için 229,36 saniyeydi. SonarQube daha geniş
bir kural kümesi kullandı ve süresine sunucu işlemleri de dahil.

Ayrı bir hız deneyinde, 23 Aralık’taki Statix derlemesiyle yeni derlemeyi
(`a30cfa5`) aynı makinede dönüşümlü çalıştırdık. Her veri seti ve sürüm için
iki ısınma turundan sonra 20 kez `statix scan --json` çalıştırdık.
`pilot-10000` veri setinde [core profilini](profiles/core.yml) kullandık.

| Medyan tarama süresi | Önceki Statix | Yeni Statix |
|---|---:|---:|
| 5.000 JavaScript dosyası | 307,07 ms | 290,41 ms |
| 5.000 JavaScript ve 5.000 Python dosyası | 479,98 ms | 488,77 ms |

[Ham ölçümlerde](results/2026-12-24-sonar/perf.json) `ms` toplam süreyi,
`ai` AI Slop motorunun süresini milisaniye olarak gösterir. `hits` erişilemeyen
kod uyarılarının sayısıdır. Her iki veri setinde de sürelerin çeyrekler arası
aralıkları örtüşüyor.

**Değiştirilmemiş kod.** Önceki pilotta yer almayan 100 depodan birer fonksiyon
seçtik. İki dilde de 25 sorunlu ve 25 kontrol örneği var. Sadece hata yakalama
kurallarında Statix 48/50, SonarQube 49/50 sorunu tespit etti. İki aracın da
50 kontrolde yanlış uyarı sayısı sıfırdı. 97 fonksiyonda ikisi de doğru karar
verdi. Birinde yalnız Statix, ikisinde yalnız SonarQube başarılı oldu.

Burada gerçek projelerden alınmış bağımsız fonksiyonları değerlendiriyoruz.
Örnekler dengeli seçildi. Başarı oranları tam bir depodaki hata sıklığını veya
ürünlerin bütün kurallardaki doğruluğunu göstermez. Pilot hız ölçümü eski
`slopdetector` derlemesine, bu doğruluk deneyi güncel `statix` derlemesine ait.

## Bir kişi VDS’te nasıl tekrarlayabilir?

Gerekenler Linux, Python 3.12+, DuckDB 2.0.1, Rust 1.88+, SonarScanner CLI,
Docker ve Acorn içeren Node.js. Bu makinede SonarScanner 8.5.0.16571,
Node.js 24.22.3 ve Acorn 8.18.0 kullanıldı. Varsayılan veri yolları
`../CodeSearchNet` ve `../pilot/perfbench/datasets/pilot-10000`.
[CodeSearchNet sürümü](https://huggingface.co/datasets/code-search-net/code_search_net/tree/bd0cf261e357a3eb5c8fba490d23ec1a1cd59555)
için Python ve JavaScript train Parquet dosyaları ve `SHA256SUMS` gerekli.
Pilot klasöründe `manifest.jsonl`, `stats.json` ve `sources` bulunmalı.

Depo kökünde bu VDS’in mevcut yollarıyla çalıştırın.

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export PYTHONPATH="/tmp/csn_estimate_lib${PYTHONPATH:+:$PYTHONPATH}"
cargo build --locked --release
python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/compare_sonar.py --isolated --output benchmarks/.work/new-quality
```

`--isolated` yerel `sonarqube:community` ve `postgres:17` imajlarıyla geçici
konteynerler açar. Sunucuyu yalnızca 127.0.0.1 üzerinde dinletir. Deneye özel
projeyi ve profilleri ayarlar. Eski pilot projesine dokunmaz. Çıkışta yalnızca
o çalışmada oluşturulan konteynerleri ve ağı kaldırır. Yeni deney için boş bir
çıktı dizini seçin. Aynı imaj etiketlerinin zamanla değişebileceğini dikkate alın.
Bu ölçümde SonarQube Community Build 26.12.0.136340 kullanıldı.

`--prepare-only` veri hazırlığını sunucuya bağlanmadan sınar. `--source`,
`--pilot`, `--node` ve `--binary` ile yerel yollar değiştirilebilir.
Ölçüler ve raporlar çıktı klasörünün `report/` altındadır. Bu VDS’teki mevcut
deneyi sunucu olmadan yeniden raporlamak için aşağıdaki komut yeterlidir.

```bash
python3 benchmarks/compare_sonar.py --report-only --output benchmarks/.work/quality
```

Kalıcı bir yerel sunucu için `--isolated` seçeneğini kaldırın. Varsayılan
`SONAR_HOST_URL` değeri `http://127.0.0.1:9000`. Boş ve ayrı bir özel projeye
Python ve JavaScript için **Sonar way comprehensive** atayın. Proje anahtarı
`--project` ile değiştirilebilir. Tarama için `SONAR_TOKEN`, gerekirse
dosyaları, açık bulguları ve analiz geçmişini okuyabilen bir kullanıcı için
`SONAR_READ_TOKEN` kullanılır. Değerleri komut satırına yazmayın.
`--trial-only` yalnız deneme çiftlerini çalıştırır. Aynı ortam ve çıktı
diziniyle tekrar başlatınca tamamlanmış taramalar korunur.

## Etiketler ve puanlama

- Statix’in [çekirdek profili](profiles/core.yml) ile SonarQube’un kapsamlı
  profili kullanılır. Yalnızca tabloda eşleşen kurallar puanlanır. İki ürünün
  kural eşikleri farklı olan parametre sayısı gibi kontrolleri puan dışındadır.
- Pilotun 10.000 kaynak özeti doğrulanır. Python AST ve Acorn ile fonksiyonlar
  çalıştırılmadan ayrıştırılır. Ayrıştırıcıların belirlediği hedefler, tohum 42,
  dosya özetleri ve beklenen kararlar tarama öncesi kaydedilir. Bir fonksiyon
  sadece bir senaryoya girer. Senaryo başına bir depodan en fazla üç kaynak alınır.
- Erişilemeyen kod için düz bir fonksiyonun son çağrısı ile son `return`
  ifadesi yer değiştirir. Ters değişimden sonra sözdizimi ağacı özgün ağaçla
  aynı olmalıdır. Python’da tek ve belirli bir istisna sınıfını yakalayan,
  `raise` içermeyen bloğun başlığı `except:` olur. JavaScript’te
  `finally` içermeyen tek yakalayıcı seçilir. Deney sürümü yalnızca
  `throw e` içerir. Kontrolün gövdesi doludur ve `throw` içermez.
- A ve B gruplarında aynı çiftin farklı sürümleri var. Her birinde 100 sorunlu
  ve 100 kontrol bulunur. `a_fmt` ve `b_fmt` sürümlerinin konum bilgisi
  çıkarılmış sözdizimi ağaçları özgün sürümlerle aynıdır. Hedef satırlar yeniden
  hesaplanır. `natural` grubu için pilot depoları ve yinelenen kaynaklar elenir.
  Python’da `except` geçen adayların sabit sıralı ilk 3.000 satırı, JavaScript’te
  `catch` geçen adayların tümü ayrıştırılır. Seçilen metinler aynen korunur.
- Önce her senaryodan beş ayrı çiftle 4 deneme taraması yapılır. Ardından
  5 grup × 2 araç × 3 tekrarla 30 tarama seri yürür. SonarQube’da otomatik
  JavaScript paket elemesi kapatılır. İşin başarı durumu, analiz kimliği, dosya
  listesi ve tarama günlükleri kontrol edilir. Son analizdeki açık uyarılar alınır.
- Bir uyarı için dosya, kural ve başlangıç satırı hedefle eşleşmelidir.
  Çağrının satır aralığı ya da yakalayıcı başlığının satırı kullanılır.
  Tekrarlar birleştirilir. Eksik analizler ayrıca kaydedilir. İlk taramada
  iki aracın iki sürümünü de incelediği çiftler aynı paydada değerlendirilir.
  Tekrar tutarlılığı ve biçim karşılaştırması her aracın kendi kararlarına bakar.
- `metrics.csv` içinde `correct` doğru ayrılan çiftleri, doğal grupta doğru
  sınıflandırılan fonksiyonları sayar. `n` ortak değerlendirilen sürüm sayısıdır.
  `cases.csv` içinde `positive` beklenen karardır. Araç sütunlarında 1 hedef
  uyarı, 0 uyarı yok, boş hücre eksik analiz anlamına gelir. Kaynak konumu
  dil, bölüm ve sıfırdan başlayan Parquet satır numarasıyla bulunur.
  Yerel `sets/` ve `raw/` klasörleri kaynak kod içerebildiğinden yayımlanmaz.
