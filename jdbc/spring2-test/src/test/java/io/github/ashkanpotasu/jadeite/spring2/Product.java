package io.github.ashkanpotasu.jadeite.spring2;

import io.hypersistence.utils.hibernate.type.json.JsonBinaryType;
import java.math.BigDecimal;
import java.sql.Blob;
import java.sql.Clob;
import java.time.Duration;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import javax.persistence.CollectionTable;
import javax.persistence.Column;
import javax.persistence.ElementCollection;
import javax.persistence.Entity;
import javax.persistence.EnumType;
import javax.persistence.Enumerated;
import javax.persistence.GeneratedValue;
import javax.persistence.Id;
import javax.persistence.JoinColumn;
import javax.persistence.Lob;
import javax.persistence.Version;
import org.hibernate.annotations.Type;
import org.hibernate.annotations.TypeDef;

/** Encja ze wszystkimi typami, których używa typowa aplikacja na Hibernate 5. */
@Entity
@TypeDef(name = "jsonb", typeClass = JsonBinaryType.class)
public class Product {
    public enum Kind { BOOK, GAME, OTHER }

    @Id
    @GeneratedValue // wspólna sekwencja hibernate_sequence
    public Long id;

    @Column(nullable = false)
    public String name;

    @Column(precision = 10, scale = 2)
    public BigDecimal price;

    @Enumerated(EnumType.ORDINAL)
    public Kind kind;

    public LocalDate released;
    public LocalDateTime starts;
    public LocalTime opens;
    public OffsetDateTime announced;
    public Duration length; // bigint z nanosekundami
    public boolean available = true;
    public double rating;
    public Float weight;
    public Short stock;
    public char code;

    @Column(name = "external_id", nullable = false)
    public UUID externalId = UUID.randomUUID();

    @Lob
    public String description;

    @Lob
    public byte[] picture;

    public byte[] thumbnail;

    @Lob
    public Blob recording;

    @Lob
    public Clob transcript;

    @Type(type = "jsonb")
    @Column(columnDefinition = "jsonb")
    public Map<String, Object> attributes = new HashMap<>();

    @ElementCollection
    @CollectionTable(name = "product_label", joinColumns = @JoinColumn(name = "product_id"))
    @Column(name = "label")
    public Set<String> labels = new HashSet<>();

    @Version
    public long version;

    protected Product() {}

    public Product(String name, BigDecimal price) {
        this.name = name;
        this.price = price;
        this.code = name.charAt(0);
    }
}
