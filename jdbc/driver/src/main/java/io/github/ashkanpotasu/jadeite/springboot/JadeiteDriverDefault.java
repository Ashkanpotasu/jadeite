package io.github.ashkanpotasu.jadeite.springboot;

import io.github.ashkanpotasu.jadeite.JadeiteDriver;
import org.springframework.boot.context.event.ApplicationEnvironmentPreparedEvent;
import org.springframework.context.ApplicationListener;
import org.springframework.core.env.ConfigurableEnvironment;
import org.springframework.core.env.PropertySource;

/**
 * Podpowiada Spring Bootowi sterownik, gdy {@code spring.datasource.url} zaczyna się od {@code jdbc:jadeite:} (Boot sam
 * zgaduje go tylko dla baz ze swojej listy). Wpisany w {@code META-INF/spring.factories}.
 *
 * <p>Nasłuchuje zdarzenia, a nie jest {@code EnvironmentPostProcessor}, bo ten w Boot 4 zmienił pakiet, a klasy użyte tutaj
 * są takie same w 2.7, 3 i 4.
 */
final class JadeiteDriverDefault implements ApplicationListener<ApplicationEnvironmentPreparedEvent> {
    private static final String PREFIX = "jdbc:jadeite:";
    private static final String URL = "spring.datasource.url";
    private static final String DRIVER = "spring.datasource.driver-class-name";

    @Override
    public void onApplicationEvent(ApplicationEnvironmentPreparedEvent event) {
        ConfigurableEnvironment environment = event.getEnvironment();
        // na końcu listy, więc sterownik podany przez użytkownika wygrywa
        environment.getPropertySources().addLast(new Source(environment));
    }

    /** Adres czyta dopiero przy pytaniu o sterownik: testy ({@code @DynamicPropertySource}) ustawiają go po tym zdarzeniu. */
    private static final class Source extends PropertySource<Object> {
        // W polu, nie w `getSource()`: do środowiska podanego jako źródło Spring Boot wchodzi i trafiałby znów tutaj, bez końca.
        private final ConfigurableEnvironment environment;

        Source(ConfigurableEnvironment environment) {
            super("jadeiteDriverDefault");
            this.environment = environment;
        }

        @Override
        public Object getProperty(String name) {
            if (!DRIVER.equals(name)) {
                return null;
            }
            String url = environment.getProperty(URL);
            boolean ours = url != null && url.regionMatches(true, 0, PREFIX, 0, PREFIX.length());
            return ours ? JadeiteDriver.class.getName() : null;
        }
    }
}
