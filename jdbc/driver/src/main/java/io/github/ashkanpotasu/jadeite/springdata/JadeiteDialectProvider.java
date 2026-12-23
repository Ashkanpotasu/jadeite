package io.github.ashkanpotasu.jadeite.springdata;

import java.sql.Connection;
import java.util.Optional;

import org.springframework.data.jdbc.core.dialect.DialectResolver;
import org.springframework.data.jdbc.core.dialect.JdbcPostgresDialect;
import org.springframework.data.relational.core.dialect.Dialect;
import org.springframework.jdbc.core.ConnectionCallback;
import org.springframework.jdbc.core.JdbcOperations;

/**
 * Dialekt dla Spring Data JDBC (3.5 i nowsze, czyli od Spring Boot 3.5): ten sam co dla PostgreSQL. Bez niego aplikacja nie wstaje
 * („Cannot determine a dialect”). Wpisany w {@code META-INF/spring.factories}.
 */
public final class JadeiteDialectProvider implements DialectResolver.JdbcDialectProvider {
    @Override
    public Optional<Dialect> getDialect(JdbcOperations operations) {
        String product = operations.execute((ConnectionCallback<String>) (Connection c) -> c.getMetaData().getDatabaseProductName());
        return "Jadeite".equals(product) ? Optional.of(JdbcPostgresDialect.INSTANCE) : Optional.empty();
    }
}
