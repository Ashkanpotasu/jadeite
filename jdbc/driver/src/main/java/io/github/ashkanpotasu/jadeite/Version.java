package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.util.Properties;

/**
 * Wersja sterownika i silnika (wydawane razem) z {@code version.properties}, który Maven wypełnia wersją z pom-a.
 * Dzięki temu wersja ustawiana z taga przy wydaniu ({@code versions:set}) trafia też do {@code DatabaseMetaData}.
 */
final class Version {
    /** Pełna wersja, np. {@code 0.2.0} albo {@code 0.2.0-SNAPSHOT}. */
    static final String FULL;
    static final int MAJOR, MINOR;

    static {
        String v = null;
        try (InputStream in = Version.class.getResourceAsStream("version.properties")) {
            if (in != null) {
                Properties p = new Properties();
                p.load(in);
                v = p.getProperty("version");
            }
        } catch (IOException e) {
            // brak pliku (np. kompilacja bez Mavena) – wersja nieznana
        }
        if (v == null || v.isBlank() || v.startsWith("${")) {
            v = "0.0.0-unknown";
        }
        FULL = v;
        String[] parts = v.split("[.-]");
        MAJOR = number(parts, 0);
        MINOR = number(parts, 1);
    }

    private static int number(String[] parts, int i) {
        try {
            return i < parts.length ? Integer.parseInt(parts[i]) : 0;
        } catch (NumberFormatException e) {
            return 0;
        }
    }

    private Version() {}
}
