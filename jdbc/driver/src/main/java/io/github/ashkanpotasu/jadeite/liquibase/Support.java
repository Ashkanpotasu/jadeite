package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;

/**
 * Rozpoznanie bazy Jadeite bez dotykania klasy {@link JadeiteDatabase}.
 *
 * <p>{@code JadeiteDatabase} dziedziczy po klasie, która istnieje dopiero w Liquibase 5. W aplikacji z Liquibase 4
 * samo {@code instanceof JadeiteDatabase} kończyło się {@code NoClassDefFoundError}. Zdarza się to tam, gdzie aplikacja
 * wybiera klasę bazy sama, a rozszerzenia bierze z całej ścieżki klas (Keycloak).
 */
final class Support {
    static final String SHORT_NAME = "jadeite";

    private Support() {
    }

    static boolean isJadeite(Database database) {
        return database != null && SHORT_NAME.equals(database.getShortName());
    }
}
