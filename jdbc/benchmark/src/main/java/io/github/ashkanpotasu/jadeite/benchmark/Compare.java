package io.github.ashkanpotasu.jadeite.benchmark;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Uruchamia {@link Workload} dla każdej bazy w osobnym procesie JVM, rundami na zmianę (temperatura procesora wpływa wtedy
 * na wszystkie tak samo), i drukuje mediany. Sumy kontrolne wyników muszą być równe we wszystkich bazach.
 * Zmienne: {@code BENCH_ROUNDS} (5), {@code BENCH_ROWS} (1 000 000).
 */
public final class Compare {
    private Compare() {}

    private record Key(String op, String db) {}

    public static void main(String[] args) throws IOException, InterruptedException {
        int rounds = env("BENCH_ROUNDS", 5);
        int rows = env("BENCH_ROWS", 1_000_000);
        Target[] targets = Target.values();
        Map<Key, List<Double>> times = new LinkedHashMap<>();
        Map<String, Long> counts = new LinkedHashMap<>();
        Map<String, String> checks = new LinkedHashMap<>();
        for (int round = 0; round < rounds; round++) {
            for (int i = 0; i < targets.length; i++) {
                Target t = targets[(i + round) % targets.length]; // w każdej rundzie zaczyna inna baza
                System.err.println("round " + (round + 1) + "/" + rounds + ": " + t);
                for (String line : run(t, rows)) {
                    String[] f = line.split("\t");
                    String op = f[1];
                    times.computeIfAbsent(new Key(op, t.name()), _ -> new ArrayList<>()).add(Double.parseDouble(f[2]));
                    counts.put(op, Long.parseLong(f[3]));
                    String before = checks.putIfAbsent(op, f[4]);
                    if (before != null && !before.equals(f[4])) {
                        throw new IllegalStateException(op + ": " + t + " returned a different result: " + f[4] + " instead of " + before);
                    }
                }
            }
        }
        System.out.println("java " + Runtime.version() + ", " + System.getProperty("os.name") + " " + System.getProperty("os.arch")
                + ", rows " + rows + ", rounds " + rounds);
        System.out.print("| operation |");
        for (Target t : targets) {
            System.out.print(" " + t + " |");
        }
        System.out.println();
        System.out.println("|---|" + "---|".repeat(targets.length));
        for (var op : counts.entrySet()) {
            StringBuilder b = new StringBuilder("| ").append(op.getKey()).append(" |");
            for (Target t : targets) {
                List<Double> list = times.get(new Key(op.getKey(), t.name()));
                if (list == null) {
                    b.append(" – |");
                    continue;
                }
                double[] s = list.stream().mapToDouble(Double::doubleValue).sorted().toArray();
                double median = s[s.length / 2];
                double spread = (s[s.length - 1] - s[0]) / median * 100;
                b.append(op.getKey().startsWith("size")
                        ? String.format(Locale.ROOT, " %.0f MiB |", median)
                        : String.format(Locale.ROOT, " %,.0f/s (%.0f%%) |", op.getValue() / median, spread));
            }
            System.out.println(b);
        }
    }

    private static int env(String name, int def) {
        String v = System.getenv(name);
        return v == null ? def : Integer.parseInt(v);
    }

    private static List<String> run(Target t, int rows) throws IOException, InterruptedException {
        Process p = new ProcessBuilder(ProcessHandle.current().info().command().orElse("java"), "-Xms4g", "-Xmx4g",
                "--enable-native-access=ALL-UNNAMED", "-cp", System.getProperty("java.class.path"), Workload.class.getName(), t.name(),
                Integer.toString(rows)).redirectError(ProcessBuilder.Redirect.INHERIT).start();
        List<String> out = new ArrayList<>();
        try (BufferedReader r = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
            for (String line; (line = r.readLine()) != null;) {
                if (line.startsWith("RESULT\t")) {
                    out.add(line);
                    System.err.println("  " + String.join(" ", Arrays.asList(line.split("\t")).subList(1, 5)));
                }
            }
        }
        if (p.waitFor() != 0) {
            throw new IOException(t + " failed with exit code " + p.exitValue());
        }
        return out;
    }
}
