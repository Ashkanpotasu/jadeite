package io.github.ashkanpotasu.jadeite.spring2;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/** Schemat z changelogu Liquibase 4.9, sprawdzany przez Hibernate ({@code ddl-auto=validate}). */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.liquibase.enabled=true"})
class LiquibaseShopTest extends ShopScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        String url = freshDatabase("liquibase");
        registry.add("spring.datasource.url", () -> url);
    }
}
