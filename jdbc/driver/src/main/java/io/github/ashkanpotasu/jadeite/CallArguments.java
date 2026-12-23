package io.github.ashkanpotasu.jadeite;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;

/**
 * Nazwy parametrów wywołania dla {@link JadeiteCallableStatement} ({@code setInt("ile", 5)}, {@code registerOutParameter("suma", ...)}):
 * tekst wywołania mówi, który znak {@code ?} jest którym argumentem, a katalog bazy – jak nazywają się argumenty funkcji
 * lub procedury. Powstaje dopiero przy pierwszym użyciu nazwy.
 */
final class CallArguments {
    /** Argument wywołania: nazwa z zapisu {@code nazwa => ?} (albo null) i numer parametru {@code $n} (0 = nie jest nim). */
    private record Argument(String name, int param) {}

    /** Wariant funkcji (nazwy można przeciążać): parametry w kolejności argumentów, a przy funkcji osobno nazwy kolumn wyniku. */
    private static final class Variant {
        final String schema;
        final List<String> names = new ArrayList<>();
        final List<Boolean> optional = new ArrayList<>();
        final List<String> outputs = new ArrayList<>();
        boolean variadic;

        Variant(String schema) {
            this.schema = schema;
        }
    }

    private final boolean function;
    private final String routine;
    private final List<Argument> arguments;
    private final List<Variant> variants;

    /** {@code sql} = tekst już po zamianie {@code ?} na {@code $n}: {@code CALL p(...)} albo {@code SELECT * FROM f(...)}. */
    CallArguments(JadeiteConnection conn, String sql, boolean function) throws SQLException {
        this.function = function;
        Scanner s = new Scanner(sql);
        String[] prefix = function ? new String[] {"select", "*", "from"} : new String[] {"call"};
        for (String word : prefix) {
            if (!word.equals(s.token())) {
                throw notACall();
            }
        }
        String schema = null;
        String name = s.identifier();
        String next = s.token();
        if (".".equals(next)) {
            schema = name;
            name = s.identifier();
            next = s.token();
        }
        if (name == null || !"(".equals(next)) {
            throw notACall();
        }
        this.routine = name;
        this.arguments = s.arguments();
        this.variants = variants(conn, schema, name, function);
    }

    private static SQLException notACall() {
        return new SQLException("Named parameters need a procedure or function call: {call p(?)} or {? = call f(?)}.", "22023");
    }

    /** Numer parametru JDBC (od 1) o tej nazwie. */
    int index(String name) throws SQLException {
        if (name == null) {
            throw new SQLException("The parameter name is null.", "22023");
        }
        int shift = function ? 1 : 0;
        int found = 0;
        String schema = null;
        for (Variant v : variants) {
            if (schema != null && !schema.equals(v.schema)) {
                break; // schemat wcześniejszy na search_path ma pierwszeństwo
            }
            if (!accepts(v)) {
                continue;
            }
            schema = v.schema;
            int i = position(v.names, name);
            int param = i < 0 ? 0 : param(v, i);
            int index = param > 0 ? param + shift : 0;
            if (index == 0 && function && !v.outputs.isEmpty() && v.outputs.get(0).equalsIgnoreCase(name)) {
                index = 1; // {? = call f(...)}: pierwsza kolumna wyniku
            }
            if (index != 0 && found != 0 && index != found) {
                throw new SQLException("The parameter name " + name + " is ambiguous: " + routine + " has several variants.", "42725");
            }
            found = index != 0 ? index : found;
        }
        if (found == 0) {
            throw new SQLException("The parameter name " + name + " was not found among the ? parameters of this call.", "22023");
        }
        return found;
    }

    /** Dokładna nazwa, a gdy jej nie ma – bez względu na wielkość liter (jak nazwy kolumn w {@link JadeiteResultSet}). */
    private static int position(List<String> names, String name) {
        int i = names.indexOf(name);
        for (int j = 0; i < 0 && j < names.size(); j++) {
            i = name.equalsIgnoreCase(names.get(j)) ? j : -1;
        }
        return i;
    }

    private int param(Variant v, int position) {
        for (int i = 0; i < arguments.size(); i++) {
            Argument a = arguments.get(i);
            if (a.name() == null ? i == position : a.name().equals(v.names.get(position))) {
                return a.param();
            }
        }
        return 0;
    }

    /** Czy te argumenty mogą być wywołaniem tego wariantu? Typów nie sprawdzamy, bo wartości mogą jeszcze nie być podane. */
    private boolean accepts(Variant v) {
        boolean[] given = new boolean[v.names.size()];
        for (int i = 0; i < arguments.size(); i++) {
            String name = arguments.get(i).name();
            int at = name == null ? i : v.names.indexOf(name);
            if (at >= given.length && v.variadic) {
                continue;
            }
            if (at < 0 || at >= given.length || given[at]) {
                return false;
            }
            given[at] = true;
        }
        for (int i = 0; i < given.length; i++) {
            if (!given[i] && !v.optional.get(i)) {
                return false;
            }
        }
        return true;
    }

    private static List<Variant> variants(JadeiteConnection conn, String schema, String name, boolean function) throws SQLException {
        String sql = "SELECT r.routine_schema, r.specific_name, p.parameter_name, p.parameter_mode, p.udt_name, p.parameter_default IS NOT NULL"
                + " FROM information_schema.routines r JOIN information_schema.parameters p"
                + " ON p.specific_name = r.specific_name AND p.specific_schema = r.specific_schema"
                + " WHERE r.routine_type = ? AND r.routine_name = ? AND "
                + (schema == null ? "r.routine_schema = ANY (current_schemas(true))" : "r.routine_schema = ?")
                + " ORDER BY array_position(current_schemas(true), r.routine_schema), r.routine_schema, r.specific_name, p.ordinal_position";
        List<Variant> variants = new ArrayList<>();
        try (JadeitePreparedStatement ps = new JadeitePreparedStatement(conn, sql, null)) {
            ps.setString(1, function ? "FUNCTION" : "PROCEDURE");
            ps.setString(2, name);
            if (schema != null) {
                ps.setString(3, schema);
            }
            try (ResultSet rs = ps.executeQuery()) {
                String last = null;
                while (rs.next()) {
                    String id = rs.getString(2);
                    if (variants.isEmpty() || !id.equals(last) || !variants.get(variants.size() - 1).schema.equals(rs.getString(1))) {
                        variants.add(new Variant(rs.getString(1)));
                        last = id;
                    }
                    Variant v = variants.get(variants.size() - 1);
                    String param = rs.getString(3) == null ? "" : rs.getString(3);
                    String mode = rs.getString(4);
                    if (function && !"IN".equals(mode)) {
                        v.outputs.add(param);
                    }
                    if (!function || !"OUT".equals(mode)) {
                        v.names.add(param);
                        v.variadic = rs.getString(5).startsWith("_");
                        v.optional.add(rs.getBoolean(6) || v.variadic);
                    }
                }
            }
        }
        return variants;
    }

    /** Czyta tekst wywołania słowo po słowie, z pominięciem komentarzy. */
    private static final class Scanner {
        private final String sql;
        private int pos;

        Scanner(String sql) {
            this.sql = sql;
        }

        /** Następny element: słowo (małymi literami), {@code $n}, nazwa w cudzysłowie lub napis (dosłownie) albo pojedynczy znak; null = koniec. */
        String token() {
            pos = SqlText.skipWsAndComments(sql, pos, sql.length());
            if (pos >= sql.length()) {
                return null;
            }
            int start = pos;
            int end = SqlText.skip(sql, pos);
            if (end > pos) {
                pos = end;
                return sql.substring(start, end);
            }
            char c = sql.charAt(pos++);
            if (c == '$' || c == '_' || Character.isLetterOrDigit(c)) {
                while (pos < sql.length() && (sql.charAt(pos) == '_' || sql.charAt(pos) == '$' || Character.isLetterOrDigit(sql.charAt(pos)))) {
                    pos++;
                }
                return sql.substring(start, pos).toLowerCase(java.util.Locale.ROOT);
            }
            if (sql.startsWith("=>", start) || sql.startsWith(":=", start)) {
                pos = start + 2;
            }
            return sql.substring(start, pos);
        }

        String identifier() {
            return name(token());
        }

        private static String name(String token) {
            if (token == null || token.isEmpty()) {
                return null;
            }
            if (token.charAt(0) == '"') {
                return token.substring(1, token.length() - 1).replace("\"\"", "\"");
            }
            return token.charAt(0) == '_' || Character.isLetter(token.charAt(0)) ? token : null;
        }

        /** Argumenty od miejsca za nawiasem otwierającym do jego pary. */
        List<Argument> arguments() {
            List<Argument> out = new ArrayList<>();
            List<String> tokens = new ArrayList<>();
            int depth = 0;
            for (String t = token(); t != null; t = token()) {
                if (depth == 0 && (t.equals(",") || t.equals(")"))) {
                    if (!tokens.isEmpty()) {
                        out.add(argument(tokens));
                    }
                    if (t.equals(")")) {
                        break;
                    }
                    tokens.clear();
                    continue;
                }
                depth += t.equals("(") || t.equals("[") ? 1 : t.equals(")") || t.equals("]") ? -1 : 0;
                tokens.add(t);
            }
            return out;
        }

        /** Parametrem jest argument z jednym {@code ?}, także z rzutowaniem ({@code ?::date}). */
        private static Argument argument(List<String> tokens) {
            boolean named = tokens.size() > 2 && (tokens.get(1).equals("=>") || tokens.get(1).equals(":="));
            int param = 0;
            for (String t : tokens) {
                if (t.length() > 1 && t.charAt(0) == '$' && Character.isDigit(t.charAt(1))) {
                    param = param == 0 ? Integer.parseInt(t.substring(1)) : -1;
                }
            }
            return new Argument(named ? name(tokens.get(0)) : null, Math.max(param, 0));
        }
    }
}
