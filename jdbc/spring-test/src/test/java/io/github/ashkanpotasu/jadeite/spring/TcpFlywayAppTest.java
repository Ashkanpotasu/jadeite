package io.github.ashkanpotasu.jadeite.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.flywaydb.core.Flyway;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/**
 * Te same scenariusze co {@link LibraryAppTest} (Flyway + Hibernate {@code validate}), ale przez tryb serwerowy:
 * aplikacja łączy się z serwerem po TCP – zmienia się tylko adres JDBC.
 */
@SpringBootTest
class TcpFlywayAppTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = TcpServer.freshDatabase("flyway");
        registry.add("spring.datasource.url", () -> url);
    }

    @Autowired
    Flyway flyway;

    @Test
    void migrationsRan() {
        assertEquals(3, flyway.info().applied().length);
        assertEquals("3", flyway.info().current().getVersion().getVersion());
        assertEquals(0, flyway.migrate().migrationsExecuted);
        flyway.validate();
    }
}