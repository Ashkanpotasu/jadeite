package io.github.ashkanpotasu.jadeite.spring;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.net.InetAddress;
import java.sql.SQLException;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.math.BigDecimal;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import javax.sql.rowset.serial.SerialBlob;
import javax.sql.rowset.serial.SerialClob;
import org.hibernate.engine.spi.SessionFactoryImplementor;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.dao.DataIntegrityViolationException;
import org.springframework.dao.PessimisticLockingFailureException;
import org.springframework.data.domain.PageRequest;
import org.springframework.data.domain.Sort;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.orm.ObjectOptimisticLockingFailureException;
import org.springframework.jdbc.support.JdbcTransactionManager;
import org.springframework.transaction.TransactionDefinition;
import org.springframework.transaction.support.TransactionTemplate;
import jakarta.persistence.EntityManager;
import jakarta.persistence.EntityManagerFactory;
import jakarta.persistence.PersistenceContext;

/**
 * Scenariusze aplikacji Spring Boot + Hibernate na Jadeite, wspólne dla schematu z migracji Flyway
 * ({@link LibraryAppTest}) i schematu tworzonego przez Hibernate ({@link HibernateDdlTest}).
 */
abstract class LibraryScenarios {
    /** Nowy plik bazy w {@code target/} (znika z {@code mvn clean}). */
    static String freshDatabase(String name) {
        try {
            Path dir = Files.createTempDirectory(Files.createDirectories(Path.of("target", "databases")), name);
            return "jdbc:jadeite:" + dir.resolve(name + ".jdt");
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    @Autowired
    AuthorRepository authors;
    @Autowired
    BookRepository books;
    @Autowired
    TagRepository tags;
    @Autowired
    TransactionTemplate tx;
    @Autowired
    JdbcTemplate jdbc;
    @Autowired
    EntityManagerFactory emf;
    @Autowired
    EventRepository events;
    @PersistenceContext
    EntityManager em;

    @Test
    void hibernateFoundTheDialect() {
        String dialect = emf.unwrap(SessionFactoryImplementor.class).getJdbcServices().getDialect().getClass().getSimpleName();
        assertEquals("JadeiteDialect", dialect);
    }

    /** {@code @Comment} w encji, {@code COMMENT ON} w migracji Flyway i {@code remarks} w Liquibase dają to samo. */
    @Test
    void commentsAreInTheMetadata() {
        List<String> remarks = jdbc.execute((org.springframework.jdbc.core.ConnectionCallback<List<String>>) c -> {
            try (var table = c.getMetaData().getTables(null, null, "event", null);
                    var column = c.getMetaData().getColumns(null, null, "event", "rating")) {
                table.next();
                column.next();
                return List.of(table.getString("REMARKS"), column.getString("REMARKS"));
            }
        });
        assertEquals(List.of("Wydarzenia", "Ocena; od 0 do 10"), remarks);
    }

    @Test
    void entitiesRelationsAndQueries() {
        Long bookId = tx.execute(s -> {
            Author lem = authors.save(new Author("Stanisław Lem"));
            Author sz = authors.save(new Author("Wisława Szymborska"));
            Book solaris = new Book("Solaris", lem, new BigDecimal("39.90"), LocalDate.of(1961, 6, 1));
            solaris.getAttributes().put("genre", "sf");
            solaris.getAttributes().put("languages", List.of("pl", "en"));
            solaris.getTags().add(tags.findByName("science-fiction").orElseThrow());
            solaris.getTags().add(tags.findByName("classic").orElseThrow());
            books.save(solaris);
            Book cyberiad = new Book("Cyberiada", lem, new BigDecimal("29.50"), LocalDate.of(1965, 1, 1));
            cyberiad.getAttributes().put("genre", "sf");
            cyberiad.setPages(320);
            books.save(cyberiad);
            Book poems = new Book("Wołanie do Yeti", sz, new BigDecimal("19.99"), LocalDate.of(1957, 1, 1));
            poems.getAttributes().put("genre", "poetry");
            poems.getTags().add(tags.findByName("poetry").orElseThrow());
            books.save(poems);
            for (int i = 0; i < 60; i++) { // więcej niż blok sekwencji (50)
                books.save(new Book("Tom " + i, sz, new BigDecimal(i), null));
            }
            return solaris.getId();
        });
        assertNotNull(bookId);

        assertEquals(List.of("Cyberiada", "Solaris"),
                books.findByAuthorNameOrderByTitle("Stanisław Lem").stream().map(Book::getTitle).toList());
        assertEquals(List.of("Solaris"), books.withTag("classic").stream().map(Book::getTitle).toList());
        assertEquals(List.of("Cyberiada", "Solaris"), books.titlesByGenre("sf"));
        assertEquals(List.of("Wołanie do Yeti"), books.findByTitleContainingIgnoreCase("YETI").stream().map(Book::getTitle).toList());

        var page = books.findByPriceLessThan(new BigDecimal("30"), PageRequest.of(1, 10, Sort.by("price").descending()));
        assertEquals(32, page.getTotalElements()); // 30 tomów po 0..29 zł, Cyberiada (29,50) i wiersze (19,99)
        assertEquals(10, page.getContent().size());
        assertEquals(new BigDecimal("20.00"), page.getContent().get(0).getPrice()); // strona 0: 29,50 i 29…21
        assertEquals(new BigDecimal("19.99"), page.getContent().get(1).getPrice());

        Object[] lem = books.statistics().stream().filter(r -> r[0].equals("Stanisław Lem")).findFirst().orElseThrow();
        assertEquals(2L, lem[1]);
        assertEquals(new BigDecimal("69.40"), lem[2]);
        assertEquals(34.7, ((Number) lem[3]).doubleValue(), 1e-9);

        tx.executeWithoutResult(s -> {
            Book b = books.findById(bookId).orElseThrow();
            assertEquals("Stanisław Lem", b.getAuthor().getName()); // leniwe ładowanie w transakcji
            assertEquals(2, b.getTags().size());
            assertEquals(Map.of("genre", "sf", "languages", List.of("pl", "en")), b.getAttributes());
            assertTrue(books.existsByExternalId(b.getExternalId()));
            b.setPrice(new BigDecimal("45.00"));
        });
        Book after = books.findById(bookId).orElseThrow();
        assertEquals(new BigDecimal("45.00"), after.getPrice());
        assertEquals(1, after.getVersion());

        assertEquals(1, (int) tx.execute(s -> books.retireOlderThan(LocalDate.of(1960, 1, 1))));
        assertEquals(Boolean.FALSE, jdbc.queryForObject("SELECT available FROM book WHERE title = 'Wołanie do Yeti'", Boolean.class));
    }

    /**
     * {@code PROPAGATION_NESTED}: Spring robi z niej savepoint ({@code Connection.setSavepoint}); błąd wewnątrz cofa tylko
     * zagnieżdżoną część. Menedżer transakcji JPA tego nie umie (dla żadnej bazy), JDBC – tak.
     */
    @Test
    void nestedTransactionsUseSavepoints() {
        JdbcTransactionManager manager = new JdbcTransactionManager(jdbc.getDataSource());
        TransactionTemplate outer = new TransactionTemplate(manager);
        TransactionTemplate nested = new TransactionTemplate(manager);
        nested.setPropagationBehavior(TransactionDefinition.PROPAGATION_NESTED);
        String insert = "INSERT INTO author (name, status, created_at) VALUES (?, 'ACTIVE', now())";
        outer.executeWithoutResult(s -> {
            jdbc.update(insert, "Nested A");
            assertThrows(DataIntegrityViolationException.class, () -> nested.executeWithoutResult(n -> {
                jdbc.update(insert, "Nested B");
                jdbc.update(insert, "Nested A"); // duplikat – cofa się tylko ta część
            }));
            nested.executeWithoutResult(n -> jdbc.update(insert, "Nested C"));
        });
        assertEquals(List.of("Nested A", "Nested C"),
                jdbc.queryForList("SELECT name FROM author WHERE name LIKE 'Nested%' ORDER BY name", String.class));
    }

    @Test
    void optimisticLockingAndConstraints() {
        Long id = tx.execute(s -> books.save(new Book("Edda", authors.save(new Author("Snorri")), new BigDecimal("100"), null)).getId());
        Book first = books.findById(id).orElseThrow();
        Book second = books.findById(id).orElseThrow();
        first.setTitle("Edda prozaiczna");
        books.save(first);
        second.setTitle("Edda poetycka");
        assertThrows(ObjectOptimisticLockingFailureException.class, () -> books.save(second));

        // UNIQUE, CHECK i rollback całej transakcji
        assertThrows(DataIntegrityViolationException.class, () -> authors.saveAndFlush(new Author("Snorri")));
        long before = authors.count();
        assertThrows(DataIntegrityViolationException.class, () -> tx.executeWithoutResult(s -> {
            authors.save(new Author("Ktoś nowy"));
            jdbc.update("UPDATE book SET pages = 0 WHERE id = ?", id);
        }));
        assertEquals(before, authors.count());
        assertFalse(authors.findByName("Ktoś nowy").isPresent());
    }

    /** Raporty w HQL (0.11.0): rollup, percentyl, ramka z EXCLUDE i „with ties”. */
    @Test
    void reportsInHql() {
        tx.executeWithoutResult(s -> {
            Author a = authors.save(new Author("Raport"));
            for (String price : List.of("10", "20", "20", "40")) {
                books.save(new Book("Raport " + price, a, new BigDecimal(price), null));
            }
        });
        tx.executeWithoutResult(s -> {
            String from = " from Book b where b.author.name = 'Raport'";
            List<Object[]> rolled = em.createQuery("select b.title, sum(b.price)" + from
                    + " group by rollup(b.title) order by b.title nulls last", Object[].class).getResultList();
            assertEquals(4, rolled.size());
            assertNull(rolled.get(3)[0]);
            assertEquals(0, new BigDecimal("90").compareTo((BigDecimal) rolled.get(3)[1]));
            Object[] row = em.createQuery("select percentile_cont(0.5) within group (order by b.price),"
                    + " percentile_disc(0.9) within group (order by b.price), mode() within group (order by b.price)" + from, Object[].class).getSingleResult();
            assertEquals(20.0, ((Number) row[0]).doubleValue());
            assertEquals(40.0, ((Number) row[1]).doubleValue());
            assertEquals(20.0, ((Number) row[2]).doubleValue());
            assertEquals(3, em.createQuery("select b.price" + from + " order by b.price fetch first 2 rows with ties", BigDecimal.class).getResultList().size());
            List<Long> others = em.createQuery("select count(*) over (order by b.price rows between unbounded preceding and unbounded following"
                    + " exclude current row)" + from, Long.class).getResultList();
            assertEquals(List.of(3L, 3L, 3L, 3L), others);
        });
        tx.executeWithoutResult(s -> {
            em.createQuery("delete from Book b where b.title like 'Raport%'").executeUpdate();
            em.createQuery("delete from Author a where a.name = 'Raport'").executeUpdate();
        });
    }

    @Test
    void manyTypesAndHqlFunctions() throws SQLException {
        Event e = new Event();
        e.kind = Event.Kind.CONCERT;
        e.status = Event.Status.PUBLISHED;
        e.starts = LocalDateTime.of(2026, 12, 31, 20, 30, 15, 123_456_000);
        e.doors = LocalTime.of(19, 45);
        e.announced = OffsetDateTime.of(2026, 6, 1, 12, 0, 0, 0, ZoneOffset.ofHours(2));
        e.length = Duration.ofMinutes(150);
        e.intermission = Duration.ofMinutes(20).plusSeconds(30).plusNanos(250_000);
        e.host = InetAddress.getLoopbackAddress();
        e.broadcast = OffsetTime.of(20, 15, 0, 0, ZoneOffset.ofHours(2));
        e.rating = 4.5;
        e.weight = 1.25f;
        e.seats = 500;
        e.code = 'K';
        e.description = "Koncert sylwestrowy ".repeat(500);
        e.poster = new byte[100_000];
        e.poster[99_999] = 7;
        e.thumbnail = new byte[] {1, 2, 3};
        e.recording = new SerialBlob(new byte[] {4, 5, 6});
        e.transcript = new SerialClob("zażółć gęślą jaźń".toCharArray());
        e.place = new Event.Place("Kraków", "Rynek Główny 1");
        e.venue = new Event.Venue("Hala \"A\", (mała)", 250, LocalDateTime.of(2020, 5, 1, 12, 30));
        e.labels.addAll(List.of("muzyka", "plener"));
        e.keywords = new String[] {"jazz", "live", null};
        e.speakers = List.of("Anna", "Piotr");
        e.scores = new int[] {10, 20, 30};
        Long id = events.save(e).id;

        tx.executeWithoutResult(s -> {
            Event r = events.findById(id).orElseThrow();
            assertEquals(Event.Kind.CONCERT, r.kind);
            assertEquals(Event.Status.PUBLISHED, r.status);
            assertEquals(e.starts, r.starts);
            assertEquals(e.doors, r.doors);
            assertEquals(e.announced.toInstant(), r.announced.toInstant());
            assertEquals(e.length, r.length);
            assertEquals(e.intermission, r.intermission);
            assertEquals("127.0.0.1", r.host.getHostAddress());
            assertTrue(e.broadcast.isEqual(r.broadcast), () -> "broadcast " + r.broadcast);
            assertEquals(1.25f, r.weight);
            assertEquals((short) 500, r.seats);
            assertEquals(1000, r.legs);
            assertEquals('K', r.code);
            assertEquals(e.description, r.description);
            assertEquals(7, r.poster[99_999]);
            assertEquals(3, r.thumbnail.length);
            try {
                assertArrayEquals(new byte[] {4, 5, 6}, r.recording.getBytes(1, 10));
                assertEquals("zażółć gęślą jaźń", r.transcript.getSubString(1, 100));
            } catch (SQLException x) {
                throw new AssertionError(x);
            }
            assertEquals(e.place, r.place);
            assertEquals(e.venue, r.venue);
            assertEquals(250, em.createQuery("select e.venue.capacity from Event e where e.id = :id and e.venue.name like 'Hala%'", Integer.class)
                    .setParameter("id", id).getSingleResult());
            assertEquals(1, em.createQuery("update Event e set e.venue.capacity = 300 where e.id = :id").setParameter("id", id).executeUpdate());
            assertEquals(new Event.Venue(e.venue.name(), 300, e.venue.opened()),
                    em.createQuery("select e.venue from Event e where e.id = :id", Event.Venue.class).setParameter("id", id).getSingleResult());
            assertEquals(Set.of("muzyka", "plener"), r.labels);
            assertArrayEquals(new String[] {"jazz", "live", null}, r.keywords);
            assertEquals(List.of("Anna", "Piotr"), r.speakers);
            assertArrayEquals(new int[] {10, 20, 30}, r.scores);
        });

        // zapytania HQL na kolumnach tablicowych (Hibernate tłumaczy na array_length, @>, array_position...)
        tx.executeWithoutResult(s -> {
            Object[] arr = em.createQuery(
                    "select array_length(e.scores), array_position(e.speakers, 'Piotr'), array_contains(e.keywords, 'jazz')"
                            + " from Event e where e.id = :id and array_contains(e.scores, 20)",
                    Object[].class).setParameter("id", id).getSingleResult();
            assertEquals(3, ((Number) arr[0]).intValue());
            assertEquals(2, ((Number) arr[1]).intValue());
            assertEquals(Boolean.TRUE, arr[2]);
        });

        tx.executeWithoutResult(s -> {
            // funkcje podstawowe
            Object[] row = em.createQuery("select upper(e.place.city), lower(e.place.city), concat(e.place.city, '!'),"
                    + " coalesce(e.weight, 0), cast(e.seats as String), length(e.place.city), abs(-e.rating),"
                    + " round(cast(e.rating as BigDecimal), 0), size(e.labels), case when e.rating > 4 then 'dobry' else 'słaby' end,"
                    + " current_date, nullif(e.seats, 500)"
                    + " from Event e where e.id = :id and e.kind in (:kinds) and e.rating between 1 and 5"
                    + " and 'muzyka' member of e.labels and e.place.city like 'Kr%' escape '\\'", Object[].class)
                    .setParameter("id", id).setParameter("kinds", List.of(Event.Kind.CONCERT, Event.Kind.MEETING))
                    .getSingleResult();
            assertEquals("KRAKÓW", row[0]);
            assertEquals("kraków", row[1]);
            assertEquals("Kraków!", row[2]);
            assertEquals(1.25, ((Number) row[3]).doubleValue());
            assertEquals("500", row[4]);
            assertEquals(6, ((Number) row[5]).intValue());
            assertEquals(4.5, ((Number) row[6]).doubleValue());
            assertEquals(5.0, ((Number) row[7]).doubleValue()); // round(numeric) zaokrągla połówki od zera
            assertEquals(2, ((Number) row[8]).intValue());
            assertEquals("dobry", row[9]);
            assertEquals(LocalDate.now(ZoneOffset.UTC), ((java.sql.Date) row[10]).toLocalDate());
            assertNull(row[11]);

            // arytmetyka dat: Hibernate dla PostgreSQL tłumaczy ją na interval, make_interval i extract(epoch ...)
            Object[] dt = em.createQuery("select e.starts + e.intermission, e.starts - 90 minute, e.starts + 2 month,"
                    + " (e.starts - e.announced) by minute, e.intermission by second"
                    + " from Event e where e.id = :id and e.starts + e.intermission > e.starts", Object[].class)
                    .setParameter("id", id).getSingleResult();
            assertEquals(e.starts.plus(e.intermission), dt[0]);
            assertEquals(e.starts.minusMinutes(90), dt[1]);
            assertEquals(LocalDateTime.of(2027, 2, 28, 20, 30, 15, 123_456_000), dt[2]);
            assertEquals(Duration.between(e.announced.toLocalDateTime().minusHours(2), e.starts).toMinutes(), ((Number) dt[3]).longValue());
            assertEquals(1230, ((Number) dt[4]).longValue()); // Hibernate czyta „by second” jako liczbę całkowitą

            // funkcje, które Hibernate tłumaczy na składnię specjalną PostgreSQL (extract, substring, position, trim, ...)
            Object[] fn = em.createQuery("select extract(year from e.starts), month(e.starts), hour(e.starts),"
                    + " extract(second from e.starts), extract(day of week from e.starts), extract(week from e.starts),"
                    + " substring(e.place.city, 2, 3), locate('ak', e.place.city), trim(both '!' from concat('!', e.place.city, '!')),"
                    + " mod(e.seats, 7), ceiling(e.rating), floor(e.rating), sqrt(e.rating * 4), power(2, 10), left(e.place.city, 2),"
                    + " right(e.place.city, 3), replace(e.place.city, 'ó', 'o'), pad(cast(e.seats as String) with 6 leading '0'),"
                    + " truncate(e.starts, month), position('w' in e.place.city), least(e.seats, 10), greatest(e.rating, 7)"
                    + " from Event e where e.id = :id and extract(year from e.starts) = 2026", Object[].class)
                    .setParameter("id", id).getSingleResult();
            assertEquals(2026, ((Number) fn[0]).intValue());
            assertEquals(12, ((Number) fn[1]).intValue());
            assertEquals(20, ((Number) fn[2]).intValue());
            assertEquals(15.123456, ((Number) fn[3]).doubleValue(), 1e-5); // Hibernate czyta sekundy jako Float
            assertEquals(5, ((Number) fn[4]).intValue()); // czwartek; Hibernate liczy dni od 1 = niedziela
            assertEquals(53, ((Number) fn[5]).intValue());
            assertEquals("rak", fn[6]);
            assertEquals(3, ((Number) fn[7]).intValue());
            assertEquals("Kraków", fn[8]);
            assertEquals(500 % 7, ((Number) fn[9]).intValue());
            assertEquals(5.0, ((Number) fn[10]).doubleValue());
            assertEquals(4.0, ((Number) fn[11]).doubleValue());
            assertEquals(Math.sqrt(18), ((Number) fn[12]).doubleValue(), 1e-12);
            assertEquals(1024.0, ((Number) fn[13]).doubleValue());
            assertEquals("Kr", fn[14]);
            assertEquals("ków", fn[15]);
            assertEquals("Krakow", fn[16]);
            assertEquals("000500", fn[17]);
            assertEquals(LocalDateTime.of(2026, 12, 1, 0, 0), fn[18]);
            assertEquals(6, ((Number) fn[19]).intValue());
            assertEquals(10, ((Number) fn[20]).intValue());
            assertEquals(7.0, ((Number) fn[21]).doubleValue());

            List<String> titles = em.createQuery("select b.title from Book b where exists (select 1 from Book o"
                    + " where o.author = b.author and o.id <> b.id) and b.author.name = 'Stanisław Lem'"
                    + " order by b.pages desc nulls last, b.title", String.class).getResultList();
            assertTrue(titles.isEmpty() || titles.equals(List.of("Cyberiada", "Solaris")), titles.toString());
            Long distinct = em.createQuery("select count(distinct e.kind) from Event e", Long.class).getSingleResult();
            assertEquals(1L, distinct);
        });

        // blokada pesymistyczna: SELECT ... FOR NO KEY UPDATE bierze pisarza i trzyma go do końca transakcji
        tx.executeWithoutResult(s -> events.lockById(id).orElseThrow().seats = 600);
        assertEquals((short) 600, events.findById(id).orElseThrow().seats);
        assertEquals(1200, events.findById(id).orElseThrow().legs);
        CountDownLatch locked = new CountDownLatch(1);
        CountDownLatch checked = new CountDownLatch(1);
        Thread holder = new Thread(() -> tx.executeWithoutResult(s -> {
            events.lockById(id).orElseThrow();
            locked.countDown();
            await(checked);
        }));
        holder.start();
        await(locked);
        // NOWAIT przy zajętej blokadzie: 55P03, który Hibernate i Spring zamieniają na wyjątek blokady
        assertThrows(PessimisticLockingFailureException.class, () -> tx.executeWithoutResult(s -> events.lockNowById(id)));
        checked.countDown();
        join(holder);
        tx.executeWithoutResult(s -> events.lockNowById(id).orElseThrow()); // blokada zwolniona
        assertEquals(1, events.count()); // pula działa dalej
    }

    private static void await(CountDownLatch latch) {
        try {
            assertTrue(latch.await(10, TimeUnit.SECONDS));
        } catch (InterruptedException e) {
            throw new IllegalStateException(e);
        }
    }

    private static void join(Thread t) {
        try {
            t.join(10_000);
            assertFalse(t.isAlive());
        } catch (InterruptedException e) {
            throw new IllegalStateException(e);
        }
    }
}
