package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.util.Locale;

/**
 * Plik biblioteki natywnej, szukany w: właściwości systemowej {@code jadeite.native.path} (ścieżka do pliku),
 * a potem w JAR-ze pod {@code native/<system>-<architektura>/} – stamtąd jest kopiowany do katalogu
 * tymczasowego (systemy ładują biblioteki tylko z plików).
 */
final class NativeLibrary {
    /** Wspólny dla {@code FfmCalls} i {@link JniCalls}: plik jest wypakowywany raz. */
    static final Path FILE = find();

    private NativeLibrary() {}

    /**
     * Nazwa platformy, np. {@code macos-aarch64}, {@code linux-x86_64}, {@code linux-musl-x86_64} (Alpine),
     * {@code windows-x86_64}.
     */
    static String platform() {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String arch = System.getProperty("os.arch", "").toLowerCase(Locale.ROOT);
        String system = os.startsWith("mac") ? "macos" : os.startsWith("windows") ? "windows" : os.startsWith("linux") ? "linux" : os;
        String cpu = switch (arch) {
            case "amd64", "x86_64" -> "x86_64";
            case "aarch64", "arm64" -> "aarch64";
            default -> arch;
        };
        if (system.equals("linux") && isMusl()) {
            system = "linux-musl"; // biblioteka zbudowana dla glibc nie załaduje się na Alpine
        }
        return system + "-" + cpu;
    }

    /** Linux z biblioteką C musl (Alpine) ma loader {@code /lib/ld-musl-<arch>.so.1} zamiast glibc. */
    private static boolean isMusl() {
        try (var loaders = Files.newDirectoryStream(Path.of("/lib"), "ld-musl-*")) {
            return loaders.iterator().hasNext();
        } catch (IOException | RuntimeException e) {
            return false;
        }
    }

    private static Path find() {
        String explicit = System.getProperty("jadeite.native.path");
        if (explicit != null) {
            return Path.of(explicit);
        }
        String name = System.mapLibraryName("jadeite_native");
        String resource = "native/" + platform() + "/" + name;
        try (InputStream in = NativeLibrary.class.getResourceAsStream(resource)) {
            if (in == null) {
                throw new IllegalStateException("Jadeite has no native library for " + platform()
                        + " (missing resource " + resource + "); set -Djadeite.native.path=<file> to use your own build");
            }
            removeStaleCopies();
            Path dir = Files.createTempDirectory(TEMP_PREFIX);
            Path file = dir.resolve(name);
            Files.copy(in, file, StandardCopyOption.REPLACE_EXISTING);
            file.toFile().deleteOnExit();
            dir.toFile().deleteOnExit();
            return file;
        } catch (IOException e) {
            throw new IllegalStateException("cannot extract the Jadeite native library", e);
        }
    }

    private static final String TEMP_PREFIX = "jadeite-";

    /**
     * Windows nie pozwala usunąć załadowanej biblioteki, więc {@code deleteOnExit} zostawia kopię w katalogu
     * tymczasowym przy każdym uruchomieniu. Sprzątamy stare kopie: te, których nikt nie używa, dają się usunąć.
     * Kopia młodsza niż godzina może właśnie powstawać w innym procesie (przed załadowaniem), więc jej nie ruszamy.
     */
    private static void removeStaleCopies() {
        if (!System.getProperty("os.name", "").toLowerCase(Locale.ROOT).startsWith("windows")) {
            return; // gdzie indziej usunięcie załadowanej biblioteki działa, a deleteOnExit wystarcza
        }
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        long hourAgo = System.currentTimeMillis() - 3_600_000;
        try (var dirs = Files.newDirectoryStream(tmp, TEMP_PREFIX + "*")) {
            for (Path dir : dirs) {
                try {
                    if (!Files.isDirectory(dir) || Files.getLastModifiedTime(dir).toMillis() > hourAgo) {
                        continue;
                    }
                    try (var files = Files.newDirectoryStream(dir)) {
                        for (Path f : files) {
                            Files.delete(f); // biblioteka w użyciu: wyjątek i katalog zostaje
                        }
                    }
                    Files.delete(dir);
                } catch (IOException | RuntimeException e) {
                    // w użyciu albo cudza – zostawiamy
                }
            }
        } catch (IOException | RuntimeException e) {
            // sprzątanie to tylko uprzejmość
        }
    }
}
