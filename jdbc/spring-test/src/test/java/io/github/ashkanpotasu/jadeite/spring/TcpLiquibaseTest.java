package io.github.ashkanpotasu.jadeite.spring;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/** Te same scenariusze co {@link LiquibaseTest} (Liquibase + Hibernate {@code validate}), ale przez TCP. */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.liquibase.enabled=true"})
class TcpLiquibaseTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = TcpServer.freshDatabase("liquibase");
        registry.add("spring.datasource.url", () -> url);
    }
}