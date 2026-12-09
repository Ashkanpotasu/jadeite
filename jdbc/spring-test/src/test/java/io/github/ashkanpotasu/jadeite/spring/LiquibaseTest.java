package io.github.ashkanpotasu.jadeite.spring;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/**
 * Te same scenariusze, ale schemat tworzy Liquibase z changelogu ({@code db/changelog}), a Hibernate go sprawdza
 * ({@code ddl-auto=validate}).
 */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.liquibase.enabled=true"})
class LiquibaseTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = freshDatabase("liquibase");
        registry.add("spring.datasource.url", () -> url);
    }
}
