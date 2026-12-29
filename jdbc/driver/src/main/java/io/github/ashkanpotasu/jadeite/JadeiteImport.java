package io.github.ashkanpotasu.jadeite;

import java.io.Console;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;
import java.util.Properties;

/**
 * Loads a {@code pg_dump} file or SQL script into a Jadeite database from the command line:
 * <pre>java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteImport [--continue-on-error] app.jdt dump.sql</pre>
 *
 * <p>The target may be a file path (created if missing) or a {@code jdbc:jadeite:...} URL (including server URLs).
 * Pass {@code -} as the script path to read from standard input.
 * Database and server passwords are supplied via {@code JADEITE_PASSWORD}, {@code JADEITE_SERVER_PASSWORD}, or {@code --password}.
 *
 * <p>Exit codes: {@code 0} = imported, {@code 1} = error (nothing loaded), {@code 2} = invalid arguments,
 * {@code 3} = imported with statement errors.
 */
public final class JadeiteImport {
    private static final String URL = "jdbc:jadeite:";
    private static final String USAGE = "usage: JadeiteImport [--continue-on-error] [--password] <database file or jdbc:jadeite: URL> <script.sql or ->";

    private JadeiteImport() {}

    /**
     * CLI entry point.
     *
     * @param args command-line arguments
     */
    public static void main(String[] args) {
        System.exit(run(args, System.in, System.out, System.err));
    }

    static int run(String[] args, InputStream stdin, PrintStream out, PrintStream err) {
        boolean continueOnError = false;
        boolean ask = false;
        List<String> names = new ArrayList<>();
        for (String a : args) {
            switch (a) {
                case "--continue-on-error" -> continueOnError = true;
                case "--password" -> ask = true;
                default -> {
                    if (a.startsWith("--")) {
                        err.println("unknown option " + a);
                        err.println(USAGE);
                        return 2;
                    }
                    names.add(a);
                }
            }
        }
        if (names.size() != 2) {
            err.println(USAGE);
            return 2;
        }
        String target = names.get(0);
        String url = target.regionMatches(true, 0, URL, 0, URL.length()) ? target : URL + target;
        boolean standard = names.get(1).equals("-");
        Path file = standard ? null : Path.of(names.get(1));
        if (!standard && !Files.isRegularFile(file)) {
            err.println("cannot read " + file); // przed otwarciem bazy, żeby literówka nie tworzyła pustego pliku
            return 2;
        }
        Properties properties = new Properties();
        put(properties, "password", System.getenv("JADEITE_PASSWORD"));
        put(properties, "serverPassword", System.getenv("JADEITE_SERVER_PASSWORD"));
        if (ask) {
            Console console = System.console();
            char[] typed = console == null ? null : console.readPassword("Database password: ");
            if (typed == null) {
                err.println("cannot ask for the password without a terminal; set JADEITE_PASSWORD");
                return 2;
            }
            try {
                if (typed.length > 0) {
                    properties.setProperty("password", new String(typed));
                }
            } finally {
                java.util.Arrays.fill(typed, '\0');
            }
        }
        try (JadeiteConnection c = (JadeiteConnection) new JadeiteDriver().connect(url, properties);
                InputStream in = standard ? null : Files.newInputStream(file)) {
            ImportResult r = c.importDump(standard ? stdin : in, continueOnError);
            for (ImportResult.Skipped s : r.skipped()) {
                err.println("line " + s.line() + ": skipped " + s.statement() + ": " + s.reason());
            }
            if (r.skippedCount() > r.skipped().size()) {
                err.println((r.skippedCount() - r.skipped().size()) + " more statements were skipped");
            }
            out.println(r.statements() + " statements, " + r.rows() + " rows, " + r.skippedCount() + " skipped");
            // lista ma najwyżej 1000 pozycji; dłuższą dają tylko błędy
            boolean failed = r.skippedCount() > r.skipped().size() || r.skipped().stream().anyMatch(ImportResult.Skipped::isError);
            return failed ? 3 : 0;
        } catch (SQLException | IOException e) {
            err.println("nothing was loaded: " + (e instanceof SQLException ? e.getMessage() : e.toString()));
            return 1;
        }
    }

    private static void put(Properties p, String key, String value) {
        if (value != null && !value.isEmpty()) {
            p.setProperty(key, value);
        }
    }
}
