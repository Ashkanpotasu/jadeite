package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.io.IOException;
import java.io.InputStream;
import java.util.List;

import liquibase.database.Database;
import liquibase.database.core.H2Database;
import liquibase.datatype.LiquibaseDataType;
import liquibase.snapshot.SnapshotGenerator;
import liquibase.sqlgenerator.SqlGenerator;
import liquibase.statement.core.CreateIndexStatement;
import liquibase.statement.core.GetViewDefinitionStatement;
import liquibase.structure.core.Sequence;
import org.junit.jupiter.api.Test;

/**
 * Pozostałe rozszerzenia działają obok Liquibase 4, w którym nie ma {@code AbstractPostgresDatabase}, więc
 * {@code JadeiteDatabase} się nie ładuje. Dotyczy aplikacji, które same wybierają klasę bazy (Keycloak); zwykły
 * Liquibase 4 pada wcześniej, na wpisie {@code META-INF/services} – jego wtyczka jeszcze nie obsługuje.
 */
class LiquibaseFourTest {
    private static final String PLUGIN = "io.github.ashkanpotasu.jadeite.liquibase.";
    private static final String MISSING = "liquibase.database.core.AbstractPostgresDatabase";

    /** Ładuje klasy wtyczki od nowa i ukrywa klasę, której nie ma w Liquibase 4. */
    private static final class LiquibaseFour extends ClassLoader {
        LiquibaseFour() {
            super(LiquibaseFourTest.class.getClassLoader());
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.equals(MISSING)) {
                throw new ClassNotFoundException(name);
            }
            if (!name.startsWith(PLUGIN)) {
                return super.loadClass(name, resolve);
            }
            synchronized (getClassLoadingLock(name)) {
                Class<?> loaded = findLoadedClass(name);
                return loaded != null ? loaded : define(name);
            }
        }

        private Class<?> define(String name) throws ClassNotFoundException {
            try (InputStream in = getResourceAsStream(name.replace('.', '/') + ".class")) {
                byte[] code = in.readAllBytes();
                return defineClass(name, code, 0, code.length);
            } catch (IOException e) {
                throw new ClassNotFoundException(name, e);
            }
        }
    }

    private static <T> T create(ClassLoader loader, String name, Class<T> type) throws ReflectiveOperationException {
        return type.cast(loader.loadClass(PLUGIN + name).getConstructor().newInstance());
    }

    @Test
    @SuppressWarnings({"unchecked", "rawtypes"}) // API generatorów Liquibase używa surowych typów
    void extensionsStayOutOfTheWay() throws Exception {
        ClassLoader loader = new LiquibaseFour();
        Database other = new H2Database();
        assertThrows(NoClassDefFoundError.class, () -> create(loader, "JadeiteDatabase", Database.class));

        SnapshotGenerator sequences = create(loader, "JadeiteSequenceSnapshotGenerator", SnapshotGenerator.class);
        assertEquals(SnapshotGenerator.PRIORITY_NONE, sequences.getPriority(Sequence.class, other));
        for (String type : List.of("JadeiteBlobType", "JadeiteUuidType", "JadeiteIntervalType")) {
            assertFalse(create(loader, type, LiquibaseDataType.class).supports(other), type);
        }
        SqlGenerator index = create(loader, "JadeiteCreateIndexGenerator", SqlGenerator.class);
        assertFalse(index.supports(new CreateIndexStatement("i", null, null, "t", false, null), other));
        SqlGenerator view = create(loader, "JadeiteViewDefinitionGenerator", SqlGenerator.class);
        assertFalse(view.supports(new GetViewDefinitionStatement(null, null, "v"), other));
    }
}
