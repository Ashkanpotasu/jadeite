package io.github.ashkanpotasu.jadeite.spring2;

import org.junit.jupiter.api.Test;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.WebApplicationType;
import org.springframework.boot.context.properties.bind.Binder;
import org.springframework.context.ConfigurableApplicationContext;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

/** Sterownik podpowiadany Spring Bootowi z adresu. Że wystarcza to całej aplikacji, sprawdzają pozostałe testy: żaden go nie podaje. */
class DriverDefaultTest {
    private static final String JADEITE = "io.github.ashkanpotasu.jadeite.JadeiteDriver";

    /** Pusta aplikacja: liczą się tylko jej ustawienia. */
    static class Empty {
    }

    private static String driver(String... arguments) {
        SpringApplication application = new SpringApplication(Empty.class);
        application.setWebApplicationType(WebApplicationType.NONE);
        try (ConfigurableApplicationContext context = application.run(arguments)) {
            return Binder.get(context.getEnvironment()).bind("spring.datasource.driver-class-name", String.class).orElse(null);
        }
    }

    @Test
    void driverComesFromTheUrl() {
        assertEquals(JADEITE, driver("--spring.datasource.url=jdbc:jadeite:app.jdt"));
        assertEquals(JADEITE, driver("--spring.datasource.url=JDBC:Jadeite:app.jdt"));
        assertEquals(JADEITE, driver("--file=app.jdt", "--spring.datasource.url=jdbc:jadeite:${file}"));
    }

    @Test
    void otherDatabasesAreLeftAlone() {
        assertNull(driver());
        assertNull(driver("--spring.datasource.url=jdbc:h2:mem:app"));
        assertNull(driver("--spring.datasource.url=jdbc:p6spy:jadeite:app.jdt"));
    }

    @Test
    void driverGivenByTheUserWins() {
        String url = "--spring.datasource.url=jdbc:jadeite:app.jdt";
        assertEquals("com.example.Own", driver(url, "--spring.datasource.driver-class-name=com.example.Own"));
        assertEquals("com.example.Own", driver(url, "--spring.datasource.driverClassName=com.example.Own"));
    }
}
