package io.github.ashkanpotasu.jadeite.flyway;

import java.sql.Connection;
import java.sql.Types;
import org.flywaydb.core.api.ResourceProvider;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.database.base.BaseDatabaseType;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;

/**
 * Obsługa Jadeite we Flyway. Flyway znajduje ją sam (ServiceLoader, {@code META-INF/services}), gdy sterownik jest
 * na ścieżce klas – nic nie trzeba konfigurować. Klasy Flyway są potrzebne dopiero wtedy, gdy Flyway jest używany.
 */
public final class JadeiteDatabaseType extends BaseDatabaseType {
    static final String DRIVER = "io.github.ashkanpotasu.jadeite.JadeiteDriver";

    @Override
    public String getName() {
        return "Jadeite";
    }

    @Override
    public int getNullType() {
        return Types.VARCHAR;
    }

    @Override
    public boolean supportsReadOnlyTransactions() {
        return true;
    }

    @Override
    public boolean handlesJDBCUrl(String url) {
        return url.startsWith("jdbc:jadeite:");
    }

    @Override
    public String getDriverClass(String url, ClassLoader classLoader) {
        return DRIVER;
    }

    @Override
    public boolean handlesDatabaseProductNameAndVersion(String productName, String productVersion, Connection connection) {
        return productName.startsWith("Jadeite"); // Flyway dopisuje wersję: „Jadeite 0.1”
    }

    @Override
    public Database<?> createDatabase(Configuration configuration, JdbcConnectionFactory factory, StatementInterceptor interceptor) {
        return new JadeiteDatabase(configuration, factory, interceptor);
    }

    @Override
    public Parser createParser(Configuration configuration, ResourceProvider resourceProvider, ParsingContext context) {
        return new JadeiteParser(configuration, context);
    }
}
