package io.github.ashkanpotasu.jadeite.spring2;

import java.math.BigDecimal;
import org.springframework.data.jpa.repository.JpaRepository;
import org.springframework.data.jpa.repository.Modifying;
import org.springframework.data.jpa.repository.Query;

public interface PaymentRepository extends JpaRepository<Payment, Long> {
    @Modifying
    @Query("update CardPayment p set p.number = 'hidden', p.amount = p.amount + 1 where p.amount < ?1")
    int hideNumbers(BigDecimal limit);

    @Modifying
    @Query("delete from Payment p where p.amount > ?1")
    int deleteLarge(BigDecimal limit);
}
