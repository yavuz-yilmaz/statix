"""Export aggregate metrics and a compact audit trail without shipping source code."""

import csv
from html import escape

from .dataset import FORMATS, RULES, save
from .scans import TOOLS

GROUPS = {
    "all": "Tümü",
    "py_dead": "Python · erişilemeyen işlem",
    "js_dead": "JavaScript · erişilemeyen işlem",
    "py_except": "Python · türsüz except",
    "js_catch": "JavaScript · gereksiz catch",
}
NAMES = {"statix": "Statix", "sonar": "SonarQube"}
SETS = {
    "paired": "Kontrollü çiftler",
    "formatted": "Biçimi değiştirilmiş çiftler",
    "natural": "Değiştirilmemiş fonksiyonlar",
}
STYLES = {"blank": "Boş satır", "comment": "Yorum", "indent": "Girinti", **GROUPS}


def pct(number):
    if number is None:
        return "—"
    value = f"{number * 100:.2f}".rstrip("0").rstrip(".").replace(".", ",")
    return "%" + value


def export_tables(dest, summary, rows):
    with (dest / "metrics.csv").open("w", encoding="utf-8-sig", newline="") as f:
        out = csv.writer(f, lineterminator="\n")
        keys = ("covered", "correct", "n", "tp", "tn", "fp", "fn", "precision", "recall", "f1", "fpr")
        out.writerow(["dataset", "group", "tool", "planned", "evaluated", *keys])
        for key in SETS:
            for group, data in summary[key].items():
                for t in TOOLS:
                    out.writerow(
                        [key, group, t, data["planned"], data["evaluated"], *(data[t][k] for k in keys)]
                    )
    with (dest / "cases.csv").open("w", encoding="utf-8-sig", newline="") as f:
        out = csv.writer(f, lineterminator="\n")
        out.writerow(
            [
                "id",
                "batch",
                "group",
                "format",
                "positive",
                "start",
                "end",
                "language",
                "split",
                "parquet_row",
                "source_sha256",
                "file_sha256",
                *(f"{t}_{i}" for t in TOOLS for i in range(1, 4)),
            ]
        )
        for r in sorted(rows, key=lambda c: (c["id"], c["batch"])):
            src = r["source"]
            out.writerow(
                [
                    r["id"],
                    r["batch"],
                    r["group"],
                    r["format"],
                    int(r["positive"]),
                    *r["span"],
                    src["language"],
                    src["split"],
                    src["row"],
                    src["sha256"],
                    r["sha256"],
                    *(None if v is None else int(v) for t in TOOLS for v in r[t]),
                ]
            )


def table(columns, records):
    head = "".join(f"<th scope=col>{escape(str(c))}</th>" for c in columns)
    body = "".join("<tr>" + "".join(f"<td>{escape(str(c))}</td>" for c in rec) + "</tr>" for rec in records)
    return f'<div class="scroll"><table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table></div>'


def details(summary, name):
    groups = summary[name]
    records = []
    for group, data in groups.items():
        for t in TOOLS:
            m = data[t]
            records.append(
                [
                    GROUPS[group],
                    NAMES[t],
                    m["tp"],
                    m["fn"],
                    m["fp"],
                    m["tn"],
                    *(pct(m[k]) for k in ("recall", "precision", "f1", "fpr")),
                ]
            )
    return table(
        [
            "Senaryo",
            "Araç",
            "Yakalanan",
            "Kaçan",
            "Yanlış uyarı",
            "Uyarısız kontrol",
            "Duyarlılık",
            "Kesinlik",
            "F1",
            "Yanlış pozitif oranı",
        ],
        records,
    )


def chart(groups):
    result = []
    for g, data in groups.items():
        if g == "all":
            continue
        labels = []
        for tool in TOOLS:
            n, d = data[tool]["correct"], data["evaluated"]
            width = 100 * n / d if d else 0
            labels.append(
                f'<div class="bar {tool}"><span>{NAMES[tool]}</span>'
                f'<i><b style="width:{width:.4f}%"></b></i>'
                f"<strong>{n} / {d}</strong></div>"
            )
        result.append(f"<article><h3>{GROUPS[g]}</h3>{''.join(labels)}</article>")
    return '<div class="charts">' + "".join(result) + "</div>"


def write(dest, summary, rows, runs, env, dataset):
    dest.mkdir(parents=True, exist_ok=True)
    export_tables(dest, summary, rows)
    counts = {
        name: len({r["source"]["repo"] for r in rows if r["batch"] == batch})
        for name, batch in (("paired", "a"), ("natural", "natural"))
    }
    save(
        dest / "summary.json",
        {
            "environment": env,
            "dataset": dataset,
            "repositories": counts,
            "rules": RULES,
            "summary": summary,
            "runs": runs,
        },
    )
    paired = summary["paired"]["all"]
    natural = summary["natural"]["all"]
    cross = paired["overlap"]
    totals = "".join(
        f"<div><strong>{paired[t]['correct']} / {paired['evaluated']}</strong>"
        f"<span>{NAMES[t]} · doğru ayrılan çift</span></div>"
        for t in TOOLS
    )

    def comparison(c):
        return f"{c['changed']} / {c['evaluated']}"

    changes = summary["format_changes"]
    consistency = summary["repeat_changes"]
    by_style = table(
        ["Değişen karar", "Statix", "SonarQube"],
        [[STYLES[k], *(comparison(changes[t][k]) for t in TOOLS)] for k in (*FORMATS, "all")],
    )
    by_group = table(
        ["Değişen karar", "Statix", "SonarQube"],
        [[GROUPS[k], *(comparison(changes[t][k]) for t in TOOLS)] for k in RULES],
    )
    repeated = table(
        ["Araç", "Tamamlanan dosya analizleri", "Üç tekrarda kararı değişen"],
        [
            [
                NAMES[t],
                f"{sum(r['files'] - len(r['skipped']) for r in runs if r['tool'] == t)} / 2700",
                comparison(consistency[t]),
            ]
            for t in TOOLS
        ],
    )
    rules = table(["Senaryo", "Statix", "SonarQube"], [[GROUPS[k], *v] for k, v in RULES.items()])
    doc = f"""<!doctype html>
<html lang="tr"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Statix ve SonarQube doğruluk deneyi</title>
<style>
*{{box-sizing:border-box}}body{{margin:0;background:#f5f6f2;color:#101421;font:17px/1.55 Arial,sans-serif}}
main,header>div{{max-width:1200px;margin:auto;padding:36px 4%}}header{{background:#101421;color:white}}
header p{{color:#dce1ed}}small{{color:#c3ff51;font:bold 14px monospace;letter-spacing:.08em}}
h1,h2,h3,p{{margin:.4em 0}}h1,h2{{line-height:1.13;letter-spacing:-.04em}}
h1{{font-size:clamp(34px,5vw,58px)}}h2{{font-size:clamp(25px,3vw,36px)}}h3{{font-size:18px}}
p{{max-width:84ch}}.totals,.charts{{display:grid;grid-template-columns:1fr 1fr;gap:20px 46px;margin:26px 0}}
.totals strong{{color:#c3ff51;display:block;font-size:clamp(32px,5vw,60px);line-height:1.1}}
section{{border-bottom:1px solid #bfc6d2;padding:14px 0 36px;margin-bottom:24px;break-inside:avoid}}
.bar{{display:grid;grid-template-columns:96px auto 64px;align-items:center;gap:10px;font-size:15px;margin-top:8px}}
.bar strong{{text-align:right}}i,b{{display:block;height:14px}}i{{background:#dce0eb}}b{{background:#243ee7}}
.sonar b{{background:#101421}}.scroll{{overflow-x:auto}}table{{width:100%;border-collapse:collapse;margin:16px 0;font-size:14px}}
td,th{{text-align:right;border-bottom:1px solid #cfd5de;padding:10px 6px;white-space:nowrap}}
th{{color:#424b61}}td:first-child,th:first-child{{text-align:left}}summary{{font-weight:bold;cursor:pointer;color:#2039c5;padding:10px 0}}
a{{color:#1a31cc}}article{{min-width:0}}.note{{color:#424b61;font-size:15px}}a:focus,summary:focus{{outline:2px solid #243ee7}}
@media(max-width:820px){{.charts{{grid-template-columns:1fr}}.totals{{gap:12px}}.totals strong{{font-size:clamp(23px,6.3vw,36px)}}}}
@media print{{header{{background:white;color:#101421}}header p,small,.totals strong{{color:#101421}}main,header>div{{padding:5px}}.scroll{{overflow:visible}}table{{font-size:9px}}}}
</style>
<header><div><small>STATIX &nbsp; / &nbsp; SONARQUBE &nbsp; · &nbsp; CODESEARCHNET</small>
<h1>Hangi araç sorunu doğru ayırdı?</h1>
<p>Her fonksiyonun iki sürümünden yalnızca birinde hedef sorun var. Başarı için araç sorunlu sürümde
ilgili satırı işaretlemeli ve kontrol sürümünde aynı uyarıyı vermemeli.</p>
<div class="totals">{totals}</div></div></header>
<main><section><h2>Kontrollü deney</h2>
<p>{counts["paired"]} depodan {paired["planned"]} fonksiyon seçildi. İlk taramada iki aracın da
her iki sürümünü incelediği {paired["evaluated"]} çift puanlandı.</p>
{chart(summary["paired"])}
<p>İki araç {cross["both"]} çifti birlikte doğru ayırdı. Yalnız Statix’in başardığı çift sayısı
{cross["statix_only"]}, yalnız SonarQube’un başardığı {cross["sonar_only"]}. İkisinin de ayıramadığı çift sayısı {cross["neither"]}.</p>
<details open><summary>Hedef uyarılar ve hata oranları</summary>{details(summary, "paired")}</details>
<p class="note">Duyarlılık, sorunlu örneklerin ne kadarının bulunduğunu gösterir. Kesinlik, hedef uyarıların
ne kadarının doğru olduğunu gösterir. F1 ikisinin harmonik ortalamasıdır. Yanlış pozitif oranının paydası
kontrol örnekleridir. Tanımsız değerler çizgiyle gösterilir.</p>
<p class="note">JavaScript’te yalnızca <code>throw e</code> ile aynı hatanın doğrudan fırlatılması hedeflendi.
Statix <code>return Promise.reject(e)</code> kalıbını da işaretliyor. Bu kapsam farkı kontrol grubunda
yanlış pozitif olarak sayılır.</p></section>
<section><h2>Değiştirilmemiş gerçek kod</h2>
<p>Önceki pilotta bulunmayan {counts["natural"]} depodan {natural["planned"]} fonksiyon seçildi. İki araçta da değerlendirilen fonksiyon sayısı {natural["evaluated"]}.
Her dilde 25 sorunlu örnek ve 25 kontrol seçildi. Bu bölümde her çubuk doğru sınıflandırılan fonksiyon sayısını gösterir.</p>
<p>Statix {natural["statix"]["correct"]}, SonarQube {natural["sonar"]["correct"]} fonksiyonda doğru karar verdi.</p>
{chart(summary["natural"])}{details(summary, "natural")}
<p class="note">Etiketler Python AST ve Acorn ile tarama öncesinde belirlendi. Örnekler dengeli seçildiği için
oranlar gerçek projelerdeki sorun sıklığını veya bütün kuralların doğruluğunu göstermez.</p></section>
<section><h2>Biçim değişince karar değişti mi?</h2>
<p>Her sürüme bir biçim değişikliği uygulandı. Konum bilgileri çıkarıldığında sözdizimi ağacı aynı kaldı.
Tablolar, ilk taramada uyarı kararı değişen sürümleri gösterir. Statix’in doğru ayırdığı çift sayısı {paired["statix"]["correct"]} → {summary["formatted"]["all"]["statix"]["correct"]}, SonarQube’un {paired["sonar"]["correct"]} → {summary["formatted"]["all"]["sonar"]["correct"]} oldu.</p>
<div class="charts">{by_style}{by_group}</div>
<details><summary>Biçim değişikliği sonrası başarı</summary>{details(summary, "formatted")}</details>
<h2>Üç taramanın tutarlılığı</h2>
<p>900 dosya sürümünün her biri üç kez tarandı. Aynı hedefte en az bir kez farklı karar veren sürümler sayıldı.</p>
{repeated}</section>
<section><h2>Ölçüm yöntemi</h2>
<p>Yalnızca hedef kural ve satır aralığındaki uyarılar sayıldı. Yinelenen uyarılar birleştirildi. Eksik analizler
başarı hesabından çıkarıldı. 20 deneme çifti sonuçlara katılmadı. Kararlar otomatik değerlendirildi.</p>{rules}
<p class="note">{escape(env["statix"])} · code-quality ve ai-slop &nbsp; / &nbsp; SonarQube {escape(env["server"])}
· Sonar way comprehensive &nbsp; / &nbsp; Örnekleme tohumu 42</p></section>
<a href="summary.json">Sonuçlar ve tarama kayıtları (JSON)</a> &nbsp; · &nbsp;
<a href="metrics.csv">Ölçümler (CSV)</a> &nbsp; · &nbsp;
<a href="cases.csv">Dosya başına kararlar (CSV)</a></main></html>"""
    (dest / "report.html").write_text(doc, encoding="utf-8")
