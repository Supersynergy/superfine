# Superfine 3.8.0

**Welcher Befehl ist schneller? Welcher Agent löst die Aufgabe günstiger?** Superfine baut auf Hyperfine auf. Du kannst Befehle mit gleicher Ausgabe vergleichen, die Wartezeit beim Programmstart aufschlüsseln oder einen günstigeren Agenten auf neuen Aufgaben gegen deinen bisherigen antreten lassen.

[Download](#installation) · [Hyperfine und Superfine](#hyperfine-und-superfine) · [Simulation](#abläufe-ohne-modellaufruf-simulieren) · [Alle 18 Befehle](#befehlsübersicht) · [English](../README.md)

**Neu in 3.8:** `agent-tune --auto-select` liefert die zu verwendende Konfiguration. Superfine bleibt bei der bisherigen Konfiguration, sofern der günstigere Kandidat nicht jede Aufgabe besteht und auf mindestens acht separaten Kontrollaufgaben Einsparungen nachweist. [Ausprobieren](#automatische-auswahl)

## Installation

[Mac · Apple Silicon](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-aarch64-apple-darwin.tar.gz) · [Mac · Intel](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-apple-darwin.tar.gz) · [Linux x64 · glibc](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-unknown-linux-gnu.tar.gz) · [Windows x64](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-pc-windows-msvc.zip) · [SHA256SUMS](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/SHA256SUMS)

Vergleiche die Prüfsumme des Archivs mit `SHA256SUMS`. Entpacke es und starte `./superfine --version` (PowerShell: `.\superfine.exe --version`). Nimm für die folgenden Beispiele den Ordner mit dem Programm in `PATH` auf. Alternativ kannst du Superfine ab Rust 1.101 aus dem Quellcode installieren:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.8.0 superfine
```

## Zwei Befehle vergleichen

Vergleiche auf macOS oder Linux das Programm `printf` mit einer Shell, die ihr eigenes `printf` ausführt. Beide geben dieselben fünf Bytes aus. Du misst die vollständigen Befehle, nicht allein den Start der Shell.

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

`--check` vergleicht vor der Messung einmal die Standardausgabe. Bei einem Unterschied bricht Superfine ab. Dateien, Fehlerausgabe und Nebenwirkungen prüft es **nicht**. Verwende nur Befehle, die du gefahrlos wiederholen kannst.

`race` wechselt die Reihenfolge **AB, BA**. So startet nicht immer derselbe Befehl zuerst. Eine negative Änderung bedeutet, dass B weniger Zeit brauchte. Für das Urteil zählt das Intervall der paarweisen Änderung:

| Urteil | Bedeutung bei der voreingestellten Schwelle von 1 % |
| --- | --- |
| `faster` / `slower` | Das ganze Intervall liegt unter −1 % bzw. über +1 %. |
| `within_noise` | Das ganze Intervall liegt innerhalb von ±1 %. |
| `inconclusive` | Die Daten lassen keine eindeutige Aussage zu. |

Mit `-r` legst du die Rundenzahl fest. Ohne diese Angabe prüft Superfine an vorab festgelegten Punkten, ob die Schätzung genau genug ist. [Statistik und Abbruchregeln](methods.md#what-the-interval-means)

## Hyperfine und Superfine

[Hyperfine 2.0.0](https://github.com/sharkdp/hyperfine/releases/tag/v2.0.0) reicht aus, wenn du Befehle messen und Messwerte exportieren willst. Superfine behält diesen [klassischen Modus](reference/commands.md) und ergänzt **18 Unterbefehle**. Die Tabelle vergleicht eingebaute Funktionen ohne zusätzliche Skripte.

| Eingebaute Funktion | Hyperfine 2.0.0 | Superfine 3.8.0 |
| --- | :---: | :---: |
| Wiederholungen, Aufwärmläufe, Vorbereitung und Aufräumen | ✓ | ✓ |
| Parameterreihen, Umgebungsvariablen und Shell-Modus | ✓ | ✓ |
| Laufzeit, CPU, Spitzenspeicher und Hardwarezähler je nach Plattform | ✓ | ✓ |
| Export als JSON, CSV, Markdown, AsciiDoc und Org | ✓ | ✓ |
| JSONL-Ausgabe pro Ergebnis | — | `--export-json-lines` |
| Wechselnde Reihenfolge AB/BA und vorheriger Ausgabevergleich | — | `race --check` |
| Genauigkeitsziel, Zeitbudget und Urteil mit Toleranzbereich | — | `race` |
| Bis zu 64 Berichte gegen eine Referenz prüfen und Rückschritte in der CI blockieren | — | `compare` |
| Erste Ausgabe, eigene Messpunkte und Prozessbaum | — | `phases` |
| Antwortzeiten im laufenden Prozess | — | `session` |
| GET-Anfragen, Zeit bis zum ersten Byte und Gesamtdauer | — | `http` |
| Eingaben bündeln und Ausgabe gegen Einzelaufrufe prüfen | — | `batch --verify` |
| Parameterreihe mit eigenem Identitätsschlüssel fortsetzen | — | `sweep --resume` |
| Parameter suchen, Kandidaten aussortieren und Sieger nachmessen | — | `search` / `supertune` |
| Precision, Recall und nDCG für Suchergebnisse | — | `score` |
| Suchkonfiguration unter Qualitätsvorgaben auswählen | — | `tune` |
| Ergebnisse aus promptfoo, Inspect, Harbor und SynergyCoder übernehmen | — | `import` |
| Agenten nach Qualität, Kosten, Token, Werkzeugaufrufen und Latenz vergleichen | — | `agent-tune` |
| Benannte Ergebnisprüfungen für jeden Lauf verlangen | — | `agent-tune --goal-check` |
| Amortisation der Optimierungskosten schätzen | — | `agent-tune --tuning-cost-usd` |
| Nur bei bestätigter Einsparung ohne beobachteten Qualitätsverlust wechseln | — | `agent-tune --auto-select` |
| Ausscheidungsrunden und Finale auf getrennten Aufgaben | — | `tournament` |
| Wiederholungen, parallele Schritte und Ersatzstrategien ohne Modellaufrufe simulieren | — | `simulate` |
| Zwischenstände prüfen, Einzelschritte belasten und Volumen hochrechnen | — | `simulate --checkpoints` |
| Je Aufgabentyp eine verfügbare Konfiguration wählen | — | `board` |
| Optionale Optimierer einrichten und in ihren Umgebungen arbeiten | — | `init` / `with` |
| Gespeicherten Bericht über MCP nur lesbar bereitstellen | — | `mcp` |

**Bestehendes Skript übernehmen?** Probiere `superfine -w 2 -r 12 'git --version'`. Beide Werkzeuge starten Befehle standardmäßig direkt. Für Shell-Ausdrücke im klassischen Modus nimm `-S`. Heißt ein Programm wie ein Unterbefehl, verwende `superfine -- 'race'`. Klassisches JSON bleibt bei Schema 2. Analyseberichte wie `race --json` nutzen `superfine/3`.

## Abläufe ohne Modellaufruf simulieren

Die Beispieldaten liegen im Repository, nicht im Programmarchiv. Starte im Hauptordner des Projekts. Wenn du noch keine Kopie hast:

```sh
git clone --branch v3.8.0 https://github.com/Supersynergy/superfine.git
cd superfine
```

Soll erst ein kleines Modell antworten? Müssen beide Modelle die Prüfung bestehen? Oder reicht ein einziger geprüfter Versuch? Mit dem [Ablaufplan](examples/replay.json) und [synthetischen Messdaten](examples/replay.jsonl) probierst du alle drei Varianten ohne Konto oder API-Schlüssel aus.

```sh
superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl \
  --samples 2000 --checkpoints 50,500 --stress-pct 10 --seed 1
```

| Ablauf | Simulierte Erfolgsquote | USD je Erfolg | Median der Laufzeit |
| --- | ---: | ---: | ---: |
| `escalate` · erst klein, bei Fehlschlag groß | 100,0 % | 0,0237 | 620 ms |
| `verified` · nur die geprüfte Variante | 76,0 % | 0,0073 | 260 ms |
| `double-check` · beide parallel, beide müssen bestehen | 25,0 % | 0,1191 | 440 ms |

`verified` kostet hier pro Erfolg am wenigsten. Verlangst du mindestens 95 % Erfolg, kommt nur `escalate` infrage. Das sind **Schätzungen aus zwei Aufgaben**. Prüfe deine Wahl vor einem Wechsel an neuen Aufgaben.

- **Stabilität:** `verified` erreicht nach 50 Ziehungen pro Aufgabe 70,0 %, nach 500 dann 74,2 % und nach 2.000 insgesamt 76,0 %. Die Zwischenstände verwenden jeweils die ersten Ziehungen desselben Laufs. Sie sind keine unabhängigen Bestätigungen.
- **Empfindlichkeit:** `--stress-pct 10` macht jeweils einen Schritt unzuverlässiger, langsamer und teurer. `--volume 500` rechnet die Gesamtwerte auf 500 Aufgaben hoch.
- **Parallelität:** `--jobs auto` lässt kleine Läufe seriell und nutzt sonst bis zu acht Worker, begrenzt durch verfügbare CPUs und 64 MiB für gleichzeitige Zeitpuffer. Braucht eine Simulation mehr Platz, läuft sie allein. `-j 1` rechnet seriell, `-j N` setzt eine Obergrenze bis 16. Bei gleichem Seed bleibt der Bericht gleich.

### Messung auf Apple Silicon

Auf einem M4 Max sank die mediane Laufzeit für 1.327 synthetische Aufgaben von **243,8 ms mit 3.6.0 auf 47,4 ms mit 3.7.0** (16 gepaarte Runden, 480 Ziehungen je Aufgabe, 9 % Stress). Der Spitzenspeicher stieg von 45,8 auf 51,7 MiB. Bei 1.139 neuen Aufgaben unter höherer Rechnerlast sank die Laufzeit im paarweisen Median über 24 Runden um 62 %.

Die Zahlen zeigen, wie lange **die Simulation** dauert. Sie sagen nichts über die Geschwindigkeit der Modelle oder von Hyperfine aus. Mit nur einem Worker war in beiden Vergleichen kein klarer Vorteil nachweisbar. [Messwerte und Ergebnisvergleich](https://github.com/Supersynergy/superfine/releases/tag/v3.7.0)

### Die passende Worker-Zahl finden

`supertune` ist ein zweiter Name für `search`. Das Beispiel erhöht die Zahl der Ziehungen und vergleicht vier Einstellungen. Als Basis dient ein Worker:

```sh
superfine supertune --check --param 'jobs=1,auto,4,8' --confirm 20 \
  'superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl --samples 50000 --stress-pct 10 --seed 1 --jobs {jobs} --json'
```

Der erste Wert ist die Basis. Der Kandidat muss dieselbe Ausgabe liefern und in neuen Messrunden schneller sein. Bleibt der Vorteil unbestätigt, endet der Befehl mit einem Fehlercode. Deine Einstellungen bleiben unverändert. Nutze für die eigentliche Entscheidung [getrennte Trainings- und Kontrollfälle](ranking.md#simulate-workflows-before-paying-for-them).

## Agenten und Suchergebnisse bewerten

### Automatische Auswahl

```sh
superfine agent-tune docs/examples/agent-runs.jsonl --baseline large --auto-select --json
```

Das Beispiel hat nur eine Kontrollaufgabe. Im Training gewinnt `small-checked`, doch `data.effective_config` bleibt `large`. Nutze für die Auswahl dieses Feld, **nicht** `selected`. Exitcode null bedeutet eine gültige Entscheidung, nicht zwingend einen Wechsel. Bei Fehlern behalte deine Einstellung. Superfine ändert keine Anbieterprofile.

Verwende echte Messungen einschließlich der Kosten für Fehlversuche und Ersatzmodelle. Wiederholungen zählen nicht als neue Aufgaben. Der Kandidat muss alle Grenzen einhalten, darf auf keiner Kontrollaufgabe bei Erfolgsquote oder mittlerem Score verlieren und muss die Kosten im Paarvergleich und im Mittel senken. [Auswahlregeln](ranking.md#agent-configurations)

### Wenn du bereits Ergebnisse hast

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
superfine agent-tune docs/examples/outcomes.jsonl --manifest --goal-check reflection
```

Die billigste Variante scheitert an einer von zwei Trainingsaufgaben. `small-checked` besteht beide und die separate Kontrollaufgabe. Mit `--baseline NAME` verlangst du einen belegten Vorteil gegenüber deiner bisherigen Einstellung.

![Die kleine Variante scheitert einmal. Die geprüfte besteht beide Aufgaben für 0,059 US-Dollar statt 0,400 beim großen Modell.](assets/agent-tune.svg)

Im zweiten Beispiel verliert `sent-only`: Die Anfrage wurde gesendet, der Erfolg aber nicht belegt. `--manifest` verlangt sechs Prüfungen mit Wahrheitswerten. Mit `--goal-check NAME` ergänzt du eigene Kriterien. Fehlt ein Pflichtfeld, bricht Superfine ab. Ist es falsch, zählt der Lauf als Fehlschlag. **Du lieferst die Prüfergebnisse.** Superfine kontrolliert die Belege nicht selbst. [Datenformat und Auswahlregeln](ranking.md#agent-configurations)

### Wenn du das Experiment noch durchführen willst

```sh
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

Das Beispiel nutzt lokale Shell-Skripte statt eines Modells. Fünf Varianten treten auf 24 Aufgaben an. Schwache Varianten scheiden früh aus. So genügen **56 statt 120 Läufe**. Auf den 16 Aufgaben im Finale erreicht `lean` dieselbe Erfolgsquote wie `careful` und benötigt im paarweisen Median 54,7 % weniger Token.

![Zwei Varianten scheiden nach zwei Aufgaben aus, eine weitere nach vier. Der Finalist tritt auf 16 neuen Aufgaben gegen die bisherige Variante an.](assets/tournament.gif)

Verwende für neue Experimente eine neue Ausgabedatei. Derselbe Befehl setzt einen unterbrochenen Lauf fort. Echte Pläne führen Befehle aus und können Geld kosten. Prüfe den Ablauf zuerst mit `--dry-run` und begrenze ihn mit `--max-runs` oder `--budget-usd`. [Planformat](ranking.md#tournaments) · [Sieger für später speichern](ranking.md#a-loop-that-learns) · [Wann ein Turnier Verbesserungen übersieht](benchmarks/false-winners/README.md)

### Wenn du eine Suchmaschine optimierst

```sh
superfine score docs/examples/rankings.jsonl
superfine tune docs/examples/rankings.jsonl --min-recall 1 --min-ndcg 0.9
```

`quick` findet im Training nur die Hälfte der relevanten Treffer. `ranked` braucht länger, erfüllt aber beide Qualitätsgrenzen und besteht die Prüfung mit einer neuen Anfrage. [Präzision, Recall und nDCG verstehen](ranking.md#how-to-read-the-scores)

## Rückschritte in der CI erkennen

Speichere zuerst eine Referenzmessung. Das Beispiel misst den Start der CLI. Ersetze den Befehl in Anführungszeichen durch deine eigene Aufgabe.

```sh
superfine race -r 32 --save before.json 'superfine --version'
```

Wiederhole den Befehl nach dem Wechsel der Programmversion mit `--save after.json`. Verwende denselben Rechner, dieselben Eingaben, denselben Befehl und dieselbe Zahl an Aufwärmläufen. `--save` überschreibt keine Berichte.

```sh
superfine compare before.json after.json --fail-on-regression
```

Die Prüfung endet bei einer belegten Verlangsamung oder einem unklaren Ergebnis mit einem Fehlercode. Gib bis zu 64 Berichte in zeitlicher Reihenfolge an, um den ersten belegten Rückschritt zu finden. Jeder wird mit derselben Basis verglichen. [Vergleich gespeicherter Berichte](methods.md#compare-revisions)

## Befehlsübersicht

| Was möchtest du tun? | Befehl und Anleitung |
| --- | --- |
| Gleichwertige Befehle oder Programmstände vergleichen | [`race`](methods.md#two-ways-to-time-a-command) · [`compare`](methods.md#compare-revisions) |
| Startzeiten, erste Ausgabe und eigene Messpunkte untersuchen | [`phases`](methods.md#phases-of-a-process) |
| Antworten in einem laufenden Prozess oder bis zu acht GET-Endpunkte messen | [`session` · `http`](methods.md#sessions-and-http) |
| Argumente bündeln oder unterbrochene Messreihen fortsetzen | [`batch`](methods.md#group-inputs-without-a-shell) · [`sweep`](methods.md#resumable-sweeps) |
| Schnellere Optionen suchen und nachmessen | [`search`](methods.md#search-for-faster-options) (auch `supertune`) |
| Suchergebnisse anhand bekannter relevanter Treffer bewerten | [`score`](ranking.md#how-to-read-the-scores) · [`tune`](ranking.md#selection) |
| Ergebnisse aus promptfoo, Inspect, Harbor oder SynergyCoder einlesen | [`import`](ranking.md#results-of-other-harnesses) |
| Vorhandene Agentenläufe auswerten oder einen Wettbewerb starten | [`agent-tune`](ranking.md#agent-configurations) · [`tournament`](ranking.md#tournaments) |
| Abläufe simulieren oder pro Aufgabentyp eine Konfiguration wählen | [`simulate`](ranking.md#simulate-workflows-before-paying-for-them) · [`board`](ranking.md#compare-across-task-categories) |
| Optionale Umgebungen für Rustuna, GEPA, DSPy und Opik einrichten oder nutzen | [`init` · `with`](methods.md#optional-engines) |
| Einem MCP-Client einen einzelnen Bericht zum Lesen bereitstellen | [`mcp`](methods.md#reports-and-agents) |

<details>
<summary>Beispiel: zwölf Git-Aufrufe durch einen ersetzen</summary>

```sh
git rev-list --max-count=12 HEAD | superfine batch --input - --verify 'git show --no-patch --format=%H --no-walk=unsorted'
```

`--verify` führt Einzelaufrufe und den gebündelten Aufruf aus und vergleicht die Standardausgabe Byte für Byte. Lass die Prüfung erst weg, wenn beide Wege dasselbe liefern. [Messungen mit Git, ripgrep und jq](benchmarks/README.md)

</details>

Im klassischen Modus schreibt `--export-json-lines` jedes Ergebnis einzeln. **Verwendest du denselben Pfad erneut, wird der bisherige Dateiinhalt beim Start gelöscht.** Zum Fortsetzen nimm `sweep --resume` mit einem Schlüssel für dieselben Eingabedaten und dieselbe Programmversion.

[Weitere Beispiele](examples/README.md) · [Klassische Optionen](reference/commands.md) · [Messverfahren](methods.md) · [Änderungen](CHANGELOG.md)

Superfine ist ein Fork von [Hyperfine](https://github.com/sharkdp/hyperfine) von David Peter und weiteren Mitwirkenden. [MIT oder Apache 2.0](../LICENSE) · [Zitierhinweis für Hyperfine](reference/upstream.cff)
