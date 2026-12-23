package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertSame;

import org.junit.jupiter.api.Test;
import org.springframework.data.jdbc.core.dialect.DialectResolver;
import org.springframework.data.jdbc.core.dialect.JdbcPostgresDialect;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.jdbc.datasource.DriverManagerDataSource;

/** Spring Data JDBC sam znajduje dialekt (`META-INF/spring.factories`). */
class SpringDataTest {
    @Test
    void dialectIsFound() {
        JdbcTemplate jdbc = new JdbcTemplate(new DriverManagerDataSource("jdbc:jadeite:mem:"));
        assertSame(JdbcPostgresDialect.INSTANCE, DialectResolver.getDialect(jdbc));
    }
}
