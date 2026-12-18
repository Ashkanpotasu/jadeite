package io.github.ashkanpotasu.jadeite.spring2;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/** Schemat tworzony przez Hibernate, w bazie w pamięci (typowe w testach na H2). */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.jpa.hibernate.ddl-auto=create-drop"})
class HibernateDdlShopTest extends ShopScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        registry.add("spring.datasource.url", () -> "jdbc:jadeite:mem:hibernate5");
    }
}
