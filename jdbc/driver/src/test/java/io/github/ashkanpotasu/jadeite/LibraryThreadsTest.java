package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Bibliotekę natywną ładuje wątek, który zaraz się kończy, a potem używają jej ciągle nowe wątki. Alokator {@code mimalloc} 3
 * wywracał wtedy cały proces Javy, dlatego sprawdzamy to w osobnym procesie (w tym biblioteka jest już załadowana).
 */
class LibraryThreadsTest {
    private static final String URL = "jdbc:jadeite:mem:threads;keepAlive=true";

    /** Obie drogi do biblioteki; na Javie starszej niż 22 w obu przypadkach działa JNI. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void threadsComeAndGo(boolean jni) throws Exception {
        List<String> command = new ArrayList<>(List.of(Path.of(System.getProperty("java.home"), "bin", "java").toString(),
                "--enable-native-access=ALL-UNNAMED", "-XX:-CreateCoredumpOnCrash", "-Djadeite.native.jni=" + jni));
        for (String name : new String[] {"jadeite.native.path", "java.io.tmpdir"}) {
            if (System.getProperty(name) != null) {
                command.add("-D" + name + "=" + System.getProperty(name));
            }
        }
        command.addAll(List.of("-cp", location(JadeiteDriver.class) + File.pathSeparator
                + location(JadeiteDriver.class).resolve("META-INF/versions/22") + File.pathSeparator + location(LibraryThreadsTest.class),
                LibraryThreadsTest.class.getName()));
        Process p = new ProcessBuilder(command).redirectErrorStream(true).start();
        String output = new String(p.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        assertTrue(p.waitFor(1, TimeUnit.MINUTES));
        assertEquals(0, p.exitValue(), output);
        String path = jni || Runtime.version().feature() < 22 ? "JniCalls" : "FfmCalls";
        assertTrue(output.contains("finished " + path), output);
    }

    private static Path location(Class<?> c) throws Exception {
        return Path.of(c.getProtectionDomain().getCodeSource().getLocation().toURI());
    }

    /** Osobny proces. */
    public static void main(String[] args) throws Exception {
        Thread first = new Thread(() -> read(1));
        first.start();
        first.join();
        for (int round = 0; round < 20; round++) {
            List<Thread> threads = new ArrayList<>();
            for (int i = 0; i < 16; i++) {
                int rows = i * 20 + 1;
                threads.add(new Thread(() -> read(rows)));
            }
            threads.forEach(Thread::start);
            for (Thread t : threads) {
                t.join();
            }
        }
        System.out.println("finished " + Native.path());
    }

    /** Wynik otwarty w tym wątku, czytany i zamykany w następnym: pamięć zwalnia inny wątek niż ten, który ją wziął. */
    private static void read(int rows) {
        try {
            Connection c = DriverManager.getConnection(URL);
            Statement s = c.createStatement();
            ResultSet rs = s.executeQuery("SELECT repeat('x', 3000) FROM generate_series(1, " + rows + ")");
            Thread reader = new Thread(() -> {
                try (c; s; rs) {
                    while (rs.next()) {
                        rs.getString(1);
                    }
                } catch (SQLException e) {
                    fail(e);
                }
            });
            reader.start();
            reader.join();
        } catch (SQLException | InterruptedException e) {
            fail(e);
        }
    }

    private static void fail(Exception e) {
        e.printStackTrace();
        Runtime.getRuntime().halt(1);
    }
}
