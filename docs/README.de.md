# Superfine 3.7

[English](../README.md) · [Download](https://github.com/Supersynergy/superfine/releases/latest) · [Beispiele](examples/README.md) · [Messprotokoll](benchmarks/README.md)

Welche Variante liefert dieselbe Antwort schneller? Superfine misst die Laufzeit und zeigt, ob sich die Ergebnisse trotz der Schwankungen unterscheiden. Bei Suchaufgaben legst du fest, welche Treffer enthalten sein müssen.

## Start

Das passende Archiv aus dem Release entpacken und im entpackten Ordner `./superfine --version` ausführen. Alternativ aus dem Quellcode installieren:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.7.0 superfine
```

## Ein fairer Vergleich

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

Beide Befehle geben dieselben fünf Bytes aus. Superfine prüft das vorab. Danach wechseln sich die beiden Befehle ab, damit eine Variante nicht immer zuerst startet. Eine negative Zeitdifferenz spricht für die zweite Variante. Überlappt das Intervall die Toleranzgrenze, bleibt das Urteil offen: `inconclusive`.

## Welche Version wurde zuerst langsamer?

Speichere auf jedem Stand denselben Lauf mit `superfine race --git -r 32 --save basis.json './mein-programm eingabe.txt'`. Verwende für die weiteren Messungen eigene Dateinamen und halte die Eingabedaten gleich.

```sh
superfine compare basis.json v1.json v2.json v3.json --fail-on-regression
```

Jede Version wird mit der Basis verglichen. `First regression: #2` heißt: Der erste belegte Rückschritt lag in `v2.json`. Auch wenn `v3.json` wieder schnell ist, schlägt die Prüfung fehl. Ein unklarer Vergleich blockiert ebenfalls, zählt aber nicht als belegter Rückschritt.

## Bessere Treffer statt nur kürzerer Laufzeit

Im ausgecheckten Repository:

```sh
superfine score docs/examples/rankings.jsonl
superfine tune docs/examples/rankings.jsonl --min-recall 1 --min-ndcg 0.9
```

Der schnellere Kandidat liefert zu wenige richtige Treffer. Nur die vollständigere Variante besteht die Kontrolle mit einer neuen Anfrage. Das Beispiel ist konstruiert.

Für Coding-Agenten übernimmt das `agent-tune`. Du gibst je erledigter Aufgabe eine Zeile an: bestanden oder nicht, Zeit, Token und Kosten.

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
```

![agent-tune mit erfundenen Beispieldaten: large ist teurer und langsamer, small besteht eine Aufgabe nicht, small-checked wird gewählt und besteht die Kontrollaufgabe](assets/agent-tune.svg)

Hier scheitert die billigste Einstellung an einer Aufgabe. Gewählt wird die günstigste, die beide schafft, und danach an einer dritten Aufgabe geprüft. Auch dieses Beispiel ist konstruiert.

Mit `--baseline NAME` wird eine Einstellung nur angenommen, wenn sie deine heutige messbar schlägt. Bleibt es unklar, behältst du die alte.

## Wie stabil ist die Simulation?

```sh
superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl --checkpoints 50,500 --samples 2000 --stress-pct 10
```

Das Beispiel zeigt drei Abläufe mit erfundenen Messwerten. Für jeden Ablauf siehst du die Erfolgsquote und die Laufzeiten nach 50, 500 und 2.000 Ziehungen pro Aufgabe. Die Zwischenstände verwenden dieselben Ziehungen wie der Endstand. Sie sind keine unabhängigen Bestätigungen. Für den Stresstest rechnet Superfine jede Stufe einmal mit schlechteren Werten durch.

`--jobs auto` verteilt größere Simulationen auf bis zu acht parallele Abläufe. `--jobs 1` rechnet seriell. Bei gleichem Seed bleibt der Bericht gleich. [Eigene Parallelität mit SuperTune messen](ranking.md#simulate-workflows-before-paying-for-them).

## Wann zählt ein Lauf als Erfolg?

```sh
superfine agent-tune docs/examples/outcomes.jsonl --manifest --goal-check reflection
```

Das Beispiel unterscheidet „Anfrage gesendet“ von „Ergebnis bestätigt“. Mit `--goal-check NAME` kannst du eigene Kriterien festlegen. Jede geforderte Prüfung muss in jeder Zeile als Wahrheitswert vorliegen. Superfine wertet diese Angaben aus, prüft aber die Belege nicht selbst. Bei einem Fehlschlag nennt es den Datensatz, die Konfiguration und das Kriterium.

## Welche Einstellung ist die beste?

`tournament` lässt mehrere Einstellungen eines Agenten auf deinen eigenen Aufgaben gegeneinander antreten. Schwache fliegen nach wenigen Aufgaben raus. Wer übrig bleibt, muss deine heutige Einstellung auf neuen Aufgaben schlagen.

```sh
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

Das Beispiel nutzt einen nachgestellten Agenten und braucht weder Modell noch Konto. Es kommt mit 56 statt 120 Läufen aus. Nach einem Abbruch macht derselbe Befehl dort weiter, wo er aufgehört hat.

![Animiertes Turnier: Zwei Einstellungen scheiden nach zwei Aufgaben aus, eine nach vier, lean schlägt careful auf 16 neuen Aufgaben](assets/tournament.gif)

Wer acht gleich gute Einstellungen testet und den niedrigsten Durchschnitt nimmt, wechselte in 142 von 200 simulierten Fällen ohne Grund. Das Turnier tat das kein einziges Mal. Dafür übersieht es echte Verbesserungen häufiger. [Zahlen und Skript](benchmarks/false-winners/README.md)

Mit `--learn champion.json` merkt sich Superfine den Sieger und lässt ihn beim nächsten Mal seinen Platz verteidigen. Ein eigener Befehl kann aus den Fehlern neue Einstellungen vorschlagen. Ergebnisse aus promptfoo und Inspect liest `superfine import`. [Alle Felder und Grenzen (Englisch)](ranking.md#tournaments)

## Adressen und Werkzeuge vergleichen

Gib zwei bis acht URLs an. Superfine ruft sie abwechselnd auf und zeigt je Adresse Median, p95 und die Zeit bis zum ersten Byte, dazu ein Urteil gegenüber der ersten:

```sh
superfine http -r 12 --warmup 1 --compressed http://localhost:8080/old http://localhost:8080/new
```

Werkzeuge in verschiedenen Sprachen vergleichst du über eine Liste in einer JSON-Datei. [Tool bench](benchmarks/tool-bench/README.md) prüft vor der Messung, ob jeder Befehl die erwartete Ausgabe liefert.

## Vom Start bis zur ersten Aktion

`phases` zeigt, wann ein Prozess entsteht, etwas ausgibt, deine Marken erreicht und endet. Die CPU-Zeit daneben verrät, ob ein Schritt rechnet oder wartet. Nur Rechenzeit wird durch schnelleren Code kürzer.

```sh
superfine phases -r 5 --tty --until first_text --tree 'claude'
superfine phases -r 3 --agent claude "claude -p 'Lies note.txt' --allowedTools Read --output-format stream-json --verbose"
```

Der zweite Befehl startet den Agenten dreimal wirklich und verbraucht Kontingent. `search` probiert Optionen durch und misst den Gewinner in neuen Runden nach:

```sh
superfine search --check --param 'j=1,2,4' 'rg --sort path -j {j} fn src'
```

`superfine init` richtet Rustuna und GEPA in eigenen Umgebungen ein, `superfine init all` zusätzlich DSPy und Opik. Der Name `optuna` bleibt als Kompatibilitätsalias erhalten und nutzt ebenfalls Rustuna; `import optuna` wird für zentrale Study/Trial-APIs auf Rustuna umgeleitet. Mit `superfine with opik python optimize.py` läuft dein Skript darin, die Telemetrie ist abgeschaltet. [Einzelheiten](methods.md#phases-of-a-process)

## Mehrere Eingaben bündeln

Mit `superfine batch` startest du ein Programm einmal für viele Eingaben. Prüfe mit `--verify`, ob die gesammelte Ausgabe wirklich bytegenau mit den Einzelaufrufen übereinstimmt, bevor du den schnelleren Weg dauerhaft verwendest. Manche Befehle ändern ihr Verhalten, sobald sie mehrere Dateien erhalten.

[Messungen mit Standardwerkzeugen](benchmarks/README.md) · [Messverfahren](methods.md) · [Bewertungsformat](ranking.md) · [Klassische Optionen](reference/commands.md)
