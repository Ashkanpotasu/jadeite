package io.github.ashkanpotasu.jadeite.spring;

import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

/**
 * Te same scenariusze co {@link HibernateDdlTest} (Hibernate {@code create-drop}), ale baza w pamięci
 * serwera TCP – pula połączeń trzyma ją przy życiu.
 */
@SpringBootTest(properties = {"spring.flyway.enabled=false", "spring.jpa.hibernate.ddl-auto=create-drop"})
class TcpHibernateDdlTest extends LibraryScenarios {
    @DynamicPropertySource
    static void database(DynamicPropertyRegistry registry) {
        registry.add("spring.datasource.url", () -> TcpServer.url("mem:hibernate-tcp"));
    }
}