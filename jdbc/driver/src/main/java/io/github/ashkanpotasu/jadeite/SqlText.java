package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/**
 * Tekst SQL po stronie sterownika: parametry JDBC {@code ?} → {@code $1, $2...} i proste rozpoznanie
 * rodzaju instrukcji. Pomija napisy ({@code '...'}, {@code E'...'}, {@code $tag$...$tag$}), identyfikatory
 * w cudzysłowach i komentarze. {@code ??} oznacza operator {@code ?} (np. JSON), jak w sterowniku PostgreSQL.
 */
final class SqlText {
    private SqlText() {}

    /** Tekst z {@code $n} zamiast {@code ?} i liczba parametrów. */
    record Translated(String sql, int params) {}

    /**
     * Przetłumaczone wywołanie {@code CallableStatement} (z ewentualnym parametrem zwracanym {@code {? = call ...}});
     * {@code parts}: zwykły SQL z kilkoma instrukcjami, inaczej {@code null}.
     */
    record CallTranslation(Translated text, List<Translated> parts, boolean hasReturn) {}

    /**
     * Tłumaczy składnię ucieczki JDBC {@code {call p(?, ?)}} / {@code {? = call f(?, ?)}} na SQL Jadeite
     * ({@code CALL p($1, $2)} / {@code SELECT * FROM f($1, $2)}). Zwykły SQL przechodzi przez {@link #translate(String)}.
     */
    static CallTranslation translateCall(String sql) throws SQLException {
        int end = codeEnd(sql);
        int start = skipWsAndComments(sql, 0, end);
        if (start >= end || sql.charAt(start) != '{') {
            return new CallTranslation(translate(sql), translateParts(sql), false);
        }
        if (sql.charAt(end - 1) != '}') {
            throw new SQLException("Malformed JDBC call escape syntax: missing closing '}'.", "42601");
        }
        String inner = sql.substring(start + 1, end - 1);
        int innerEnd = inner.length();
        boolean hasReturn = false;
        int pos = skipWsAndComments(inner, 0, innerEnd);
        if (pos < innerEnd && inner.charAt(pos) == '?') {
            int j = skipWsAndComments(inner, pos + 1, innerEnd);
            if (j < innerEnd && inner.charAt(j) == '=') {
                hasReturn = true;
                pos = skipWsAndComments(inner, j + 1, innerEnd);
            }
        }
        if (innerEnd - pos < 4
                || !inner.regionMatches(true, pos, "call", 0, 4)
                || (pos + 4 < innerEnd && !Character.isWhitespace(inner.charAt(pos + 4))
                    && !inner.startsWith("/*", pos + 4) && !inner.startsWith("--", pos + 4))) {
            throw JadeiteConnection.unsupported("JDBC escape syntax");
        }
        int bodyStart = skipWsAndComments(inner, pos + 4, innerEnd);
        String body = inner.substring(bodyStart).trim();
        if (body.isEmpty() || codeEnd(body) == 0) {
            throw new SQLException("Malformed JDBC call escape syntax: missing routine name.", "42601");
        }
        if (!hasParens(body)) {
            int insertAt = codeEnd(body);
            body = body.substring(0, insertAt) + "()" + body.substring(insertAt);
        }
        String rewritten = (hasReturn ? "SELECT * FROM " : "CALL ") + body;
        Translated t = translate(rewritten);
        return new CallTranslation(new Translated(t.sql(), t.params() + (hasReturn ? 1 : 0)), null, hasReturn);
    }

    static int skipWsAndComments(String s, int i, int end) {
        while (i < end) {
            if (Character.isWhitespace(s.charAt(i))) {
                i++;
            } else if (s.startsWith("--", i) || s.startsWith("/*", i)) {
                int next = skip(s, i);
                if (next <= i) {
                    break;
                }
                i = next;
            } else {
                break;
            }
        }
        return i;
    }

    /** Czy w tekście poza napisami, identyfikatorami i komentarzami występuje {@code (}. */
    private static boolean hasParens(String s) {
        int i = 0, len = s.length();
        while (i < len) {
            int next = skip(s, i);
            if (next > i) {
                i = next;
                continue;
            }
            if (s.charAt(i) == '(') {
                return true;
            }
            i++;
        }
        return false;
    }

    /** Instrukcje z tekstu, w którym jest ich kilka (każda liczy parametry od {@code $1}); {@code null} = najwyżej jedna. */
    static List<Translated> translateParts(String sql) {
        List<String> texts = split(sql);
        return texts.size() < 2 ? null : texts.stream().map(SqlText::translate).toList();
    }

    static Translated translate(String sql) {
        StringBuilder out = new StringBuilder(sql.length() + 8);
        int n = 0;
        int i = 0, len = sql.length();
        while (i < len) {
            int end = skip(sql, i);
            if (end > i) {
                out.append(sql, i, end);
                i = end;
                continue;
            }
            char c = sql.charAt(i);
            if (c == '?') {
                if (i + 1 < len && sql.charAt(i + 1) == '?') {
                    out.append('?');
                    i += 2;
                } else {
                    out.append('$').append(++n);
                    i++;
                }
                continue;
            }
            out.append(c);
            i++;
        }
        return new Translated(out.toString(), n);
    }

    /**
     * Instrukcje rozdzielone średnikami (poza napisami i komentarzami), bez pustych. Średniki w treści funkcji
     * {@code BEGIN ATOMIC ... END} niczego nie dzielą.
     */
    static List<String> split(String sql) {
        if (sql.indexOf(';') < 0) {
            return List.of(sql);
        }
        List<String> parts = new ArrayList<>();
        int start = 0, i = 0, len = sql.length();
        int body = 0; // ile END zamyka treść funkcji (CASE też kończy się słowem END)
        String previous = "";
        while (i <= len) {
            if (i < len && isWordChar(sql.charAt(i)) && skip(sql, i) == i) {
                int from = i;
                while (i < len && (isWordChar(sql.charAt(i)) || sql.charAt(i) == '$')) {
                    i++;
                }
                String word = sql.substring(from, i).toLowerCase(Locale.ROOT);
                if (body == 0) {
                    body = word.equals("atomic") && previous.equals("begin") ? 1 : 0;
                } else if (from == 0 || sql.charAt(from - 1) != '.') {
                    body += word.equals("case") ? 1 : word.equals("end") ? -1 : 0;
                }
                previous = word;
            } else if (i == len || sql.charAt(i) == ';' && body == 0) {
                String part = sql.substring(start, i);
                if (codeEnd(part) > 0) {
                    parts.add(part);
                }
                start = ++i;
            } else {
                i = Math.max(skip(sql, i), i + 1);
            }
        }
        return parts;
    }

    /** Słowa (małymi literami) poza napisami, komentarzami i nawiasami – do rozpoznania rodzaju instrukcji. */
    static List<String> words(String sql) {
        List<String> words = new ArrayList<>();
        int i = 0, len = sql.length(), depth = 0;
        while (i < len) {
            int end = skip(sql, i);
            if (end > i) {
                i = end;
                continue;
            }
            char c = sql.charAt(i);
            if (Character.isLetter(c) || c == '_') {
                int start = i;
                while (i < len && (Character.isLetterOrDigit(sql.charAt(i)) || sql.charAt(i) == '_' || sql.charAt(i) == '$')) {
                    i++;
                }
                if (depth == 0) {
                    words.add(sql.substring(start, i).toLowerCase(Locale.ROOT));
                }
            } else {
                depth += c == '(' ? 1 : c == ')' ? -1 : 0;
                i++;
            }
        }
        return words;
    }

    /**
     * Koniec treści instrukcji: pozycja za ostatnim znakiem, który nie jest białym znakiem, średnikiem ani częścią
     * komentarza. Tu można dopisać dalszą część instrukcji (np. {@code RETURNING}) – za końcowym komentarzem
     * {@code --} trafiłaby do komentarza.
     */
    static int codeEnd(String sql) {
        int end = 0, i = 0, len = sql.length();
        while (i < len) {
            int next = skip(sql, i);
            if (next > i) {
                if (!sql.startsWith("--", i) && !sql.startsWith("/*", i)) {
                    end = next; // napis albo identyfikator w cudzysłowie
                }
                i = next;
                continue;
            }
            char c = sql.charAt(i);
            if (!Character.isWhitespace(c) && c != ';') {
                end = i + 1;
            }
            i++;
        }
        return end;
    }

    /** Koniec napisu, identyfikatora w cudzysłowie albo komentarza zaczynającego się w {@code i}; {@code i}, gdy nic takiego. */
    static int skip(String s, int i) {
        int len = s.length();
        char c = s.charAt(i);
        char next = i + 1 < len ? s.charAt(i + 1) : '\0';
        if (c == '\'') {
            return quoted(s, i + 1, '\'', false);
        }
        if ((c == 'e' || c == 'E') && next == '\'' && (i == 0 || !isWordChar(s.charAt(i - 1)))) {
            return quoted(s, i + 2, '\'', true);
        }
        if (c == '"') {
            return quoted(s, i + 1, '"', false);
        }
        if (c == '-' && next == '-') {
            // jak w rdzeniu (i w PostgreSQL): komentarz kończy też samo \r
            int j = i + 2;
            while (j < len && s.charAt(j) != '\n' && s.charAt(j) != '\r') {
                j++;
            }
            return Math.min(j + 1, len);
        }
        if (c == '/' && next == '*') {
            int depth = 1, j = i + 2;
            while (j < len && depth > 0) {
                if (s.startsWith("/*", j)) {
                    depth++;
                    j += 2;
                } else if (s.startsWith("*/", j)) {
                    depth--;
                    j += 2;
                } else {
                    j++;
                }
            }
            return j;
        }
        if (c == '$' && (i == 0 || !isWordChar(s.charAt(i - 1)))) {
            int j = i + 1;
            while (j < len && (Character.isLetter(s.charAt(j)) || s.charAt(j) == '_' || (j > i + 1 && Character.isDigit(s.charAt(j))))) {
                j++;
            }
            if (j < len && s.charAt(j) == '$') {
                String tag = s.substring(i, j + 1);
                int end = s.indexOf(tag, j + 1);
                return end < 0 ? len : end + tag.length();
            }
        }
        return i;
    }

    private static boolean isWordChar(char c) {
        return Character.isLetterOrDigit(c) || c == '_';
    }

    /** Koniec napisu; podwojony znak zamykający jest częścią napisu, w {@code E'...'} także {@code \x}. */
    private static int quoted(String s, int j, char quote, boolean backslash) {
        int len = s.length();
        while (j < len) {
            char c = s.charAt(j);
            if (backslash && c == '\\') {
                j += 2;
            } else if (c == quote) {
                if (j + 1 < len && s.charAt(j + 1) == quote) {
                    j += 2;
                } else {
                    // E'...' może mieć dalszy ciąg w następnej linii; w zwykłym napisie to po prostu drugi napis
                    int more = backslash ? continued(s, j + 1) : -1;
                    if (more < 0) {
                        return j + 1;
                    }
                    j = more;
                }
            } else {
                j++;
            }
        }
        return len;
    }

    /** Miejsce za apostrofem, który w następnej linii zaczyna dalszy ciąg napisu; -1, gdy go nie ma. */
    private static int continued(String s, int i) {
        boolean newLine = false;
        for (int len = s.length(); i < len; i++) {
            char c = s.charAt(i);
            if (c == '-' && s.startsWith("--", i)) {
                while (i < len && s.charAt(i) != '\n' && s.charAt(i) != '\r') {
                    i++;
                }
                newLine = i < len;
            } else if (c == '\n' || c == '\r') {
                newLine = true;
            } else if (c == '\'' && newLine) {
                return i + 1;
            } else if (c != ' ' && c != '\t' && c != 0x0b && c != '\f') {
                return -1;
            }
        }
        return -1;
    }
}
