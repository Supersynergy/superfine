# Superfine 3.1

[English](../README.md) · [Download](https://github.com/Supersynergy/superfine/releases/tag/v3.1.0) · [Messprotokoll](benchmarks/README.md)

Welche Variante liefert dieselbe Antwort schneller? Superfine misst die Laufzeit und zeigt, ob sich die Ergebnisse trotz der Schwankungen unterscheiden. Bei Suchaufgaben legst du fest, welche Treffer enthalten sein müssen.

## Start

Das passende Archiv aus dem Release entpacken und im entpackten Ordner `./superfine --version` ausführen. Alternativ aus dem Quellcode installieren:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.1.0 superfine
```

## Ein fairer Vergleich

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

Beide Befehle geben dieselben fünf Bytes aus. Superfine prüft das vorab. Danach wechseln sich die beiden Befehle ab, damit eine Variante nicht immer zuerst startet. Eine negative Zeitdifferenz spricht für die zweite Variante. Überlappt das Intervall die Toleranzgrenze, bleibt das Urteil offen: `inconclusive`.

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

## Mehrere Eingaben bündeln

Mit `superfine batch` startest du ein Programm einmal für viele Eingaben. Prüfe mit `--verify`, ob die gesammelte Ausgabe wirklich bytegenau mit den Einzelaufrufen übereinstimmt, bevor du den schnelleren Weg dauerhaft verwendest. Manche Befehle ändern ihr Verhalten, sobald sie mehrere Dateien erhalten.

[Messungen mit Standardwerkzeugen](benchmarks/README.md) · [Messverfahren](methods.md) · [Bewertungsformat](ranking.md) · [Klassische Optionen](reference/commands.md)
