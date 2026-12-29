package io.github.ashkanpotasu.jadeite;

import java.io.Console;
import java.io.PrintStream;
import java.nio.file.Path;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;

/**
 * Recovers surviving data from a damaged Jadeite database file into a new verified file from the command line:
 * <pre>java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteRecover [--password] damaged.jdt recovered.jdt</pre>
 *
 * <p>The source file and its WAL file are never modified, and an existing target file is never overwritten.
 * Supply the password for an encrypted database via {@code JADEITE_PASSWORD} or {@code --password}.
 *
 * <p>Exit codes: {@code 0} = clean recovery (no damaged pages, skipped entries, or warnings),
 * {@code 1} = error (nothing recovered), {@code 2} = invalid arguments,
 * {@code 3} = recovered with data loss or warnings.
 */
public final class JadeiteRecover {
    private static final String USAGE = "usage: JadeiteRecover [--password] <damaged.jdt> <recovered.jdt>";

    private JadeiteRecover() {}

    /**
     * CLI entry point.
     *
     * @param args command-line arguments
     */
    public static void main(String[] args) {
        System.exit(run(args, System.out, System.err));
    }

    static int run(String[] args, PrintStream out, PrintStream err) {
        boolean ask = false;
        List<String> names = new ArrayList<>();
        for (String a : args) {
            switch (a) {
                case "--help", "-h" -> {
                    out.println(USAGE);
                    return 0;
                }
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
        String password = System.getenv("JADEITE_PASSWORD");
        if (password != null && password.isEmpty()) {
            password = null;
        }
        if (ask) {
            Console console = System.console();
            char[] typed = console == null ? null : console.readPassword("Database password: ");
            if (typed == null) {
                err.println("cannot ask for the password without a terminal; set JADEITE_PASSWORD");
                return 2;
            }
            try {
                password = typed.length == 0 ? null : new String(typed);
            } finally {
                java.util.Arrays.fill(typed, '\0');
            }
        }
        Path source = Path.of(names.get(0));
        Path target = Path.of(names.get(1));
        try {
            RecoverResult r = JadeiteDriver.recover(source, target, password);
            for (String w : r.warnings()) {
                err.println("warning: " + w);
            }
            out.println(r.tables() + " tables, " + r.rows() + " rows (" + r.rowsSkipped() + " skipped), "
                    + r.kvEntries() + " kv (" + r.kvSkipped() + " skipped), "
                    + r.damagedPages() + " damaged pages, " + r.warnings().size() + " warnings");
            boolean clean = r.rowsSkipped() == 0 && r.kvSkipped() == 0 && r.damagedPages() == 0 && r.warnings().isEmpty();
            return clean ? 0 : 3;
        } catch (SQLException e) {
            err.println("recovery failed: " + e.getMessage());
            return 1;
        }
    }
}
