# Jadeite – instrukcje dla agentów

Projekt rozwijają na zmianę trzy narzędzia: **Claude Code** (VS Code, czyta `CLAUDE.md` sam), **Antigravity** i **Qwen Code** (czytają ten plik).
Żeby wszystkie miały ten sam kontekst:

- **Jedynym źródłem kontekstu jest [`CLAUDE.md`](CLAUDE.md)** – decyzje właściciela, plan, stan, format pliku, zasady pracy.
  Przeczytaj go w całości przed pierwszą zmianą i aktualizuj tak samo jak dotąd (nie twórz tu jego kopii ani osobnych notatek).
- **Praca przerwana w połowie** (koniec limitu, ucięty czat): zanim skończysz, zapisz stan w sekcji
  „Przekazanie pracy” na początku `CLAUDE.md` (co zrobione, co zostało, co niezatwierdzone, jakie testy przechodzą).
  Po zakończeniu kroku wyczyść ją. Na starcie zawsze ją sprawdź – i `git status`/`git log`, bo inne narzędzie mogło coś zmienić.
- Commity jak dotąd: opis po angielsku, na końcu `Co-Authored-By:` z nazwą modelu.
