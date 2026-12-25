package io.github.ashkanpotasu.jadeite.spring;

import jakarta.persistence.CollectionTable;
import jakarta.persistence.Column;
import jakarta.persistence.ElementCollection;
import jakarta.persistence.Embeddable;
import jakarta.persistence.Embedded;
import jakarta.persistence.Entity;
import jakarta.persistence.EnumType;
import jakarta.persistence.Enumerated;
import jakarta.persistence.GeneratedValue;
import jakarta.persistence.Id;
import jakarta.persistence.JoinColumn;
import jakarta.persistence.Lob;
import org.hibernate.annotations.Comment;
import org.hibernate.annotations.GeneratedColumn;
import org.hibernate.annotations.JdbcTypeCode;
import org.hibernate.annotations.Struct;
import org.hibernate.type.SqlTypes;
import java.net.InetAddress;
import java.sql.Blob;
import java.sql.Clob;
import java.time.Duration;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/** Encja z typami i konstrukcjami, których nie ma w {@link Book}. */
@Entity
@Comment("Wydarzenia")
@SuppressWarnings("deprecation") // następcy (comment w JPA 3.2) nie ma w Spring Boot 3
public class Event {
    public enum Kind { MEETING, CONCERT, LECTURE }
    public enum Status { DRAFT, PUBLISHED, CANCELLED }

    @Embeddable
    public record Place(String city, String street) {}

    /** Jedna kolumna typu złożonego: {@code CREATE TYPE venue AS (...)}. */
    @Embeddable
    @Struct(name = "venue", attributes = {"name", "capacity", "opened"})
    public record Venue(String name, Integer capacity, LocalDateTime opened) {}

    @Id
    @GeneratedValue
    public Long id;

    @Enumerated(EnumType.ORDINAL)
    public Kind kind;

    @Enumerated(EnumType.STRING)
    @JdbcTypeCode(SqlTypes.NAMED_ENUM)
    public Status status;

    public LocalDateTime starts;
    public LocalTime doors;
    public OffsetDateTime announced;
    public Duration length; // domyślnie w Hibernate: numeric(21) z nanosekundami (także dla PostgreSQL)

    @JdbcTypeCode(SqlTypes.INTERVAL_SECOND) // kolumna interval second(6), jak w PostgreSQLDialect
    public Duration intermission;

    @JdbcTypeCode(SqlTypes.INET)
    public InetAddress host;

    @JdbcTypeCode(SqlTypes.TIME_WITH_TIMEZONE) // bez tego Hibernate daje zwykłe time (w UTC), także dla PostgreSQL
    public OffsetTime broadcast;
    @Comment("Ocena; od 0 do 10")
    public double rating;
    public Float weight;
    public Short seats;

    @GeneratedColumn("seats * 2") // liczy ją baza: GENERATED ALWAYS AS (...) STORED
    public Integer legs;
    public char code;

    @Lob
    public String description;

    @Lob
    public byte[] poster;

    public byte[] thumbnail;

    @Lob
    public Blob recording;

    @Lob
    public Clob transcript;

    @Embedded
    public Place place;

    public Venue venue;

    @ElementCollection
    @CollectionTable(name = "event_label", joinColumns = @JoinColumn(name = "event_id"))
    @Column(name = "label")
    public Set<String> labels = new HashSet<>();

    /** Kolumny tablicowe PostgreSQL: tablica Javy, prymitywna tablica i lista. */
    public String[] keywords;

    @JdbcTypeCode(SqlTypes.ARRAY)
    public List<String> speakers;

    public int[] scores;
}
