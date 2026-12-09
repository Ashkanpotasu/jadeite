package io.github.ashkanpotasu.jadeite.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.flywaydb.core.Flyway;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/**
 * Test akceptacyjny fazy 9b: aplikacja Spring Boot + Hibernate + Flyway na Jadeite. Konfiguracja to adres JDBC
 * i klasa sterownika; schemat tworzy Flyway z migracji pisanych dla PostgreSQL, a Hibernate go sprawdza
 * ({@code ddl-auto=validate}).
 */
@SpringBootTest
class LibraryAppTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = freshDatabase("flyway");
        registry.add("spring.datasource.url", () -> url);
    }

    @Autowired
    Flyway flyway;

    @Test
    void migrationsRan() {
        assertEquals(3, flyway.info().applied().length);
        assertEquals("3", flyway.info().current().getVersion().getVersion());
        // ponowna migracja nic nie robi, a walidacja zgadza się ze stanem
        assertEquals(0, flyway.migrate().migrationsExecuted);
        flyway.validate();
    }
}
