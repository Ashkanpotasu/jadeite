package io.github.ashkanpotasu.jadeite.spring2;

import static org.junit.jupiter.api.Assertions.assertEquals;

import org.flywaydb.core.Flyway;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/** Schemat z migracji Flyway 8.5, sprawdzany przez Hibernate ({@code ddl-auto=validate}). */
@SpringBootTest
class FlywayShopTest extends ShopScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = freshDatabase("flyway");
        registry.add("spring.datasource.url", () -> url);
    }

    @Autowired
    Flyway flyway;

    @Test
    void migrationsRan() {
        assertEquals("2", flyway.info().current().getVersion().getVersion());
        assertEquals(0, flyway.migrate().migrationsExecuted);
        flyway.validate();
    }
}
