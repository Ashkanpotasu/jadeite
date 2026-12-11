package io.github.ashkanpotasu.jadeite.spring;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/**
 * Te same scenariusze, ale schemat tworzy Hibernate ({@code ddl-auto=create-drop}, typowe w testach na H2), a tagi
 * – {@code import.sql}. Sprawdza DDL, który generuje {@code JadeiteDialect}. Baza w pamięci, jak {@code jdbc:h2:mem:}
 * w takich testach (pula połączeń trzyma ją przy życiu).
 */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.jpa.hibernate.ddl-auto=create-drop"})
class HibernateDdlTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        registry.add("spring.datasource.url", () -> "jdbc:jadeite:mem:hibernate");
    }
}
