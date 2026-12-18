package io.github.ashkanpotasu.jadeite.spring2;

import java.math.BigDecimal;
import java.util.List;
import java.util.Optional;
import java.util.UUID;
import javax.persistence.LockModeType;
import javax.persistence.QueryHint;
import org.springframework.data.domain.Page;
import org.springframework.data.domain.Pageable;
import org.springframework.data.jpa.repository.JpaRepository;
import org.springframework.data.jpa.repository.Lock;
import org.springframework.data.jpa.repository.Modifying;
import org.springframework.data.jpa.repository.Query;
import org.springframework.data.jpa.repository.QueryHints;

public interface ProductRepository extends JpaRepository<Product, Long> {
    Page<Product> findByPriceLessThan(BigDecimal price, Pageable page);

    List<Product> findByNameContainingIgnoreCase(String part);

    boolean existsByExternalId(UUID externalId);

    @Query("select distinct p from Product p join fetch p.labels l where l = ?1")
    List<Product> withLabel(String label);

    @Query(value = "SELECT name FROM product WHERE attributes ->> 'genre' = ?1 ORDER BY name", nativeQuery = true)
    List<String> namesByGenre(String genre);

    @Modifying
    @Query("update Product p set p.available = false where p.price > ?1")
    int withdrawExpensive(BigDecimal price);

    @Lock(LockModeType.PESSIMISTIC_WRITE)
    @Query("select p from Product p where p.id = ?1")
    Optional<Product> lockById(Long id);

    /** Bez czekania: Hibernate dopisuje {@code NOWAIT}. */
    @Lock(LockModeType.PESSIMISTIC_WRITE)
    @QueryHints(@QueryHint(name = "javax.persistence.lock.timeout", value = "0"))
    @Query("select p from Product p where p.id = ?1")
    Optional<Product> lockNowById(Long id);
}
