package io.github.ashkanpotasu.jadeite.spring;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/** Te same scenariusze z kilkoma piszącymi naraz ({@code concurrentWrites=true}; 0.13.0, 25d). */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.jpa.hibernate.ddl-auto=create-drop"})
class ConcurrentWritesAppTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        registry.add("spring.datasource.url", () -> "jdbc:jadeite:mem:concurrent;concurrentWrites=true");
    }
}
