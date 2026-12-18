package io.github.ashkanpotasu.jadeite.spring2;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.math.BigDecimal;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.SQLException;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import javax.persistence.EntityManager;
import javax.persistence.EntityManagerFactory;
import javax.persistence.PersistenceContext;
import javax.sql.rowset.serial.SerialBlob;
import javax.sql.rowset.serial.SerialClob;
import org.hibernate.Version;
import org.hibernate.engine.spi.SessionFactoryImplementor;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.dao.DataIntegrityViolationException;
import org.springframework.dao.PessimisticLockingFailureException;
import org.springframework.data.domain.PageRequest;
import org.springframework.data.domain.Sort;
import org.springframework.jdbc.core.JdbcTemplate;
import org.springframework.orm.ObjectOptimisticLockingFailureException;
import org.springframework.transaction.support.TransactionTemplate;

/** Scenariusze aplikacji Spring Boot 2.7, wspólne dla schematu z Flyway, Liquibase i z samego Hibernate. */
abstract class ShopScenarios {
    /** Nowy plik bazy w {@code target/} (znika z {@code mvn clean}). */
    static String freshDatabase(String name) {
        try {
            Path dir = Files.createTempDirectory(Files.createDirectories(Path.of("target", "databases")), name);
            return "jdbc:jadeite:" + dir.resolve(name + ".jdt");
        } catch (IOException e) {
            throw new java.io.UncheckedIOException(e);
        }
    }

    @Autowired
    CustomerRepository customers;
    @Autowired
    ProductRepository products;
    @Autowired
    PaymentRepository payments;
    @Autowired
    TransactionTemplate tx;
    @Autowired
    JdbcTemplate jdbc;
    @Autowired
    EntityManagerFactory emf;
    @PersistenceContext
    EntityManager em;

    @Test
    void hibernateFoundTheDialect() {
        assertTrue(Version.getVersionString().startsWith("5.6."), Version.getVersionString());
        String dialect = emf.unwrap(SessionFactoryImplementor.class).getJdbcServices().getDialect().getClass().getSimpleName();
        assertEquals("JadeiteHibernate5Dialect", dialect);
    }

    @Test
    void everyTypeComesBackUnchanged() {
        Product p = new Product("Koncert", new BigDecimal("39.90"));
        p.kind = Product.Kind.GAME;
        p.released = LocalDate.of(2026, 12, 31);
        p.starts = LocalDateTime.of(2026, 12, 31, 20, 30, 15, 123_456_000);
        p.opens = LocalTime.of(19, 45);
        p.announced = OffsetDateTime.of(2026, 6, 1, 12, 0, 0, 0, ZoneOffset.ofHours(-3));
        p.length = Duration.ofMinutes(150).plusNanos(250);
        p.rating = 4.5;
        p.weight = 1.25f;
        p.stock = 500;
        p.description = "Koncert sylwestrowy ".repeat(500);
        p.picture = new byte[100_000];
        p.picture[99_999] = 7;
        p.thumbnail = new byte[] {1, 2, 3};
        try {
            p.recording = new SerialBlob(new byte[] {4, 5, 6});
            p.transcript = new SerialClob("zażółć gęślą jaźń".toCharArray());
        } catch (SQLException e) {
            throw new AssertionError(e);
        }
        p.attributes.put("genre", "music");
        p.attributes.put("languages", List.of("pl", "en"));
        p.labels.addAll(List.of("muzyka", "plener"));
        Long id = products.save(p).id;

        tx.executeWithoutResult(s -> {
            Product r = products.findById(id).orElseThrow();
            assertEquals(p.price, r.price);
            assertEquals(p.kind, r.kind);
            assertEquals(p.released, r.released);
            assertEquals(p.starts, r.starts);
            assertEquals(p.opens, r.opens);
            assertEquals(p.announced.toInstant(), r.announced.toInstant());
            assertEquals(p.length, r.length);
            assertEquals(1.25f, r.weight);
            assertEquals((short) 500, r.stock);
            assertEquals('K', r.code);
            assertEquals(p.externalId, r.externalId);
            assertEquals(p.description, r.description);
            assertEquals(7, r.picture[99_999]);
            assertArrayEquals(p.thumbnail, r.thumbnail);
            try {
                assertArrayEquals(new byte[] {4, 5, 6}, r.recording.getBytes(1, 10));
                assertEquals("zażółć gęślą jaźń", r.transcript.getSubString(1, 100));
            } catch (SQLException e) {
                throw new AssertionError(e);
            }
            assertEquals(Map.of("genre", "music", "languages", List.of("pl", "en")), r.attributes);
            assertEquals(Set.of("muzyka", "plener"), r.labels);
        });
        assertEquals(List.of("Koncert"), products.namesByGenre("music"));
        assertTrue(products.existsByExternalId(p.externalId));
        assertEquals(1, products.withLabel("plener").size());

        // funkcje HQL, które Hibernate 5 tłumaczy na SQL PostgreSQL
        Object[] row = em.createQuery("select upper(p.name), concat(p.name, '!'), coalesce(p.weight, 0), str(p.stock),"
                + " length(p.name), abs(-p.rating), size(p.labels), case when p.rating > 4 then 'dobry' else 'słaby' end,"
                + " nullif(p.stock, 500), year(p.starts), month(p.starts), substring(p.name, 2, 3), locate('cer', p.name),"
                + " trim(both '!' from concat('!', p.name, '!')), mod(p.stock, 7), sqrt(p.rating * 4), cast(p.rating as string)"
                + " from Product p where p.id = :id and p.kind in (:kinds) and p.released > '2026-01-01'"
                + " and 'muzyka' member of p.labels and p.name like 'Kon%' escape '\\'", Object[].class)
                .setParameter("id", id).setParameter("kinds", List.of(Product.Kind.GAME, Product.Kind.OTHER)).getSingleResult();
        assertEquals("KONCERT", row[0]);
        assertEquals("Koncert!", row[1]);
        assertEquals(1.25, ((Number) row[2]).doubleValue());
        assertEquals("500", row[3]);
        assertEquals(7, ((Number) row[4]).intValue());
        assertEquals(4.5, ((Number) row[5]).doubleValue());
        assertEquals(2, ((Number) row[6]).intValue());
        assertEquals("dobry", row[7]);
        assertNull(row[8]);
        assertEquals(2026, ((Number) row[9]).intValue());
        assertEquals(12, ((Number) row[10]).intValue());
        assertEquals("onc", row[11]);
        assertEquals(4, ((Number) row[12]).intValue());
        assertEquals("Koncert", row[13]);
        assertEquals(500 % 7, ((Number) row[14]).intValue());
        assertEquals(Math.sqrt(18), ((Number) row[15]).doubleValue(), 1e-12);
        assertEquals("4.5", row[16]);
    }

    /** Ta sama chwila po zapisie i odczycie, a w bazie widać ją tak samo, jak zapisałaby ją czysta instrukcja SQL. */
    @Test
    void instantsDoNotDependOnTheZoneOfTheJvm() {
        Instant moment = Instant.parse("2026-07-01T10:15:30.123456Z");
        Customer c = new Customer("Chwila");
        c.createdAt = moment;
        Long id = customers.save(c).id;
        assertEquals(moment, customers.findById(id).orElseThrow().createdAt);
        if ("timestamp with time zone".equals(jdbc.queryForObject("SELECT data_type FROM information_schema.columns"
                + " WHERE table_name = 'customer' AND column_name = 'created_at'", String.class))) {
            assertEquals(1, jdbc.queryForObject("SELECT count(*) FROM customer WHERE id = ?"
                    + " AND created_at = TIMESTAMPTZ '2026-07-01 10:15:30.123456+00'", Integer.class, id));
        }
        assertEquals(1L, em.createQuery("select count(c) from Customer c where c.id = :id and c.createdAt = :at", Long.class)
                .setParameter("id", id).setParameter("at", moment).getSingleResult());
    }

    @Test
    void pagesAndBulkChanges() {
        tx.executeWithoutResult(s -> {
            for (int i = 0; i < 60; i++) {
                products.save(new Product("Tom " + i, new BigDecimal(i)));
            }
        });
        var page = products.findByPriceLessThan(new BigDecimal("30"), PageRequest.of(1, 10, Sort.by("price").descending()));
        assertEquals(30, page.getTotalElements());
        assertEquals(new BigDecimal("19.00"), page.getContent().get(0).price);
        assertEquals(1, products.findByNameContainingIgnoreCase("TOM 42").size());
        assertEquals(10, (int) tx.execute(s -> products.withdrawExpensive(new BigDecimal("49"))));
    }

    @Test
    void bulkChangesOfJoinedInheritance() {
        tx.executeWithoutResult(s -> {
            Customer c = customers.save(new Customer("Płatnik"));
            for (int i = 1; i <= 20; i++) {
                payments.save(i % 2 == 0 ? new Payment.Card(c, new BigDecimal(i), "4111-" + i)
                        : new Payment.Transfer(c, new BigDecimal(i), "PL" + i));
            }
        });
        assertEquals(4, (int) tx.execute(s -> payments.hideNumbers(new BigDecimal("10"))));
        assertEquals(4, jdbc.queryForObject("SELECT count(*) FROM card_payment WHERE number = 'hidden'", Integer.class));
        assertEquals(0, (int) tx.execute(s -> payments.hideNumbers(new BigDecimal("-1"))));
        assertEquals(10, (int) tx.execute(s -> payments.deleteLarge(new BigDecimal("10.5"))));
        assertEquals(10, payments.count());
        assertEquals(5, jdbc.queryForObject("SELECT count(*) FROM transfer_payment", Integer.class));
    }

    @Test
    void lockingAndConstraints() {
        Long id = products.save(new Product("Edda", new BigDecimal("100"))).id;
        Product first = products.findById(id).orElseThrow();
        Product second = products.findById(id).orElseThrow();
        first.name = "Edda prozaiczna";
        products.save(first);
        second.name = "Edda poetycka";
        assertThrows(ObjectOptimisticLockingFailureException.class, () -> products.save(second));

        customers.save(new Customer("Snorri"));
        assertThrows(DataIntegrityViolationException.class, () -> customers.saveAndFlush(new Customer("Snorri")));
        assertThrows(DataIntegrityViolationException.class, () -> tx.executeWithoutResult(s -> {
            customers.save(new Customer("Ktoś nowy"));
            jdbc.update("UPDATE customer SET name = NULL WHERE name = 'Snorri'");
        }));
        assertFalse(customers.findByName("Ktoś nowy").isPresent());

        CountDownLatch locked = new CountDownLatch(1);
        CountDownLatch checked = new CountDownLatch(1);
        Thread holder = new Thread(() -> tx.executeWithoutResult(s -> {
            products.lockById(id).orElseThrow();
            locked.countDown();
            await(checked);
        }));
        holder.start();
        await(locked);
        assertThrows(PessimisticLockingFailureException.class, () -> tx.executeWithoutResult(s -> products.lockNowById(id)));
        checked.countDown();
        try {
            holder.join(10_000);
        } catch (InterruptedException e) {
            throw new IllegalStateException(e);
        }
        assertFalse(holder.isAlive());
        tx.executeWithoutResult(s -> products.lockNowById(id).orElseThrow());
    }

    private static void await(CountDownLatch latch) {
        try {
            assertTrue(latch.await(10, TimeUnit.SECONDS));
        } catch (InterruptedException e) {
            throw new IllegalStateException(e);
        }
    }
}
