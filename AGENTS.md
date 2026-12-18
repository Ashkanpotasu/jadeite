# Jadeite – instrukcje dla agentów

Projekt rozwijają na zmianę trzy narzędzia: **Claude Code** (VS Code, czyta `CLAUDE.md` sam), **Antigravity** i **Qwen Code** (czytają ten plik).
Żeby wszystkie miały ten sam kontekst:

- **Jedynym źródłem kontekstu jest [`CLAUDE.md`](CLAUDE.md)** – decyzje właściciela, plan, stan, format pliku, zasady pracy.
  Przeczytaj go w całości przed pierwszą zmianą i aktualizuj tak samo jak dotąd (nie twórz tu jego kopii ani osobnych notatek).
- **Archiwum w `docs/`** (nie czytaj na starcie, tylko w razie potrzeby): [`docs/history.md`](docs/history.md) – opisy zakończonych kroków,
  [`docs/benchmarks.md`](docs/benchmarks.md) – pomiary wydajności. Po zakończeniu kroku jego opis dopisz tam, a w `CLAUDE.md` zostaw jedną linię
  w planie i popraw opisy, które przestały być prawdziwe.
- **Praca przerwana w połowie** (koniec limitu, ucięty czat): zanim skończysz, zapisz stan w sekcji
  „Przekazanie pracy” na początku `CLAUDE.md` (co zrobione, co zostało, co niezatwierdzone, jakie testy przechodzą).
  Po zakończeniu kroku wyczyść ją (opis do `docs/history.md`). Na starcie zawsze ją sprawdź – i `git status`/`git log`, bo inne narzędzie mogło coś zmienić.
- Commity robi właściciel; proponuj gotowy opis po angielsku, a na końcu `Co-Authored-By:` z podpisem narzędzia, które **naprawdę** wykonało pracę:
  Claude Code – `Claude Opus 5.5 <noreply@anthropic.com>`, Antigravity – `Antigravity (Gemini 4 Neon) <noreply@google.com>`, Qwen Code – `Qwen-Coder <qwen-coder@alibabacloud.com>`. Nie kopiuj podpisu z wcześniejszych
  commitów (12 z 14–15 grudnia 2026 ma `GPT-6 Luna` – prawdopodobnie z generatora opisów w RustRoverze, nie od autora kodu).
