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
 * Flyway database type integration for Jadeite, discovered automatically via {@link java.util.ServiceLoader}.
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
        return url != null && url.regionMatches(true, 0, "jdbc:jadeite:", 0, "jdbc:jadeite:".length());
    }

    @Override
    public String getDriverClass(String url, ClassLoader classLoader) {
        return DRIVER;
    }

    @Override
    public boolean handlesDatabaseProductNameAndVersion(String productName, String productVersion, Connection connection) {
        return productName != null && productName.startsWith("Jadeite"); // Flyway dopisuje wersję: „Jadeite 0.1”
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
