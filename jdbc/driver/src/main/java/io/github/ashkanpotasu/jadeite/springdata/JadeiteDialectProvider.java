package io.github.ashkanpotasu.jadeite.springdata;

import java.sql.Connection;
import java.util.Optional;

import org.springframework.data.jdbc.core.dialect.DialectResolver;
import org.springframework.data.jdbc.core.dialect.JdbcPostgresDialect;
import org.springframework.data.relational.core.dialect.Dialect;
import org.springframework.jdbc.core.ConnectionCallback;
import org.springframework.jdbc.core.JdbcOperations;

/**
 * Spring Data JDBC dialect provider for Jadeite (3.5 and newer, corresponding to Spring Boot 3.5+).
 * Discovered via {@code META-INF/spring.factories}.
 */
public final class JadeiteDialectProvider implements DialectResolver.JdbcDialectProvider {
    @Override
    public Optional<Dialect> getDialect(JdbcOperations operations) {
        String product = operations.execute((ConnectionCallback<String>) (Connection c) -> c.getMetaData().getDatabaseProductName());
        return "Jadeite".equals(product) ? Optional.of(JdbcPostgresDialect.INSTANCE) : Optional.empty();
    }
}
