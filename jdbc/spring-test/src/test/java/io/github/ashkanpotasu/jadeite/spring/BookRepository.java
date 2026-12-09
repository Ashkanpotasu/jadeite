package io.github.ashkanpotasu.jadeite.spring;

import java.math.BigDecimal;
import java.util.List;
import org.springframework.data.domain.Page;
import org.springframework.data.domain.Pageable;
import org.springframework.data.jpa.repository.JpaRepository;
import org.springframework.data.jpa.repository.Modifying;
import org.springframework.data.jpa.repository.Query;
import org.springframework.data.repository.query.Param;

public interface BookRepository extends JpaRepository<Book, Long> {
    List<Book> findByAuthorNameOrderByTitle(String name);

    Page<Book> findByPriceLessThan(BigDecimal price, Pageable page);

    List<Book> findByTitleContainingIgnoreCase(String part);

    @Query("select distinct b from Book b join fetch b.author left join fetch b.tags t where t.name = :tag")
    List<Book> withTag(@Param("tag") String tag);

    @Query("select b.author.name, count(b), sum(b.price), avg(b.price) from Book b group by b.author.name order by b.author.name")
    List<Object[]> statistics();

    @Query(value = "SELECT title FROM book WHERE attributes ->> 'genre' = :genre ORDER BY title", nativeQuery = true)
    List<String> titlesByGenre(@Param("genre") String genre);

    @Modifying
    @Query("update Book b set b.available = false where b.published < :date")
    int retireOlderThan(@Param("date") java.time.LocalDate date);

    boolean existsByExternalId(java.util.UUID externalId);
}
