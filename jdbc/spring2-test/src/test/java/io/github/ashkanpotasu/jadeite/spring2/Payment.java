package io.github.ashkanpotasu.jadeite.spring2;

import java.math.BigDecimal;
import javax.persistence.Entity;
import javax.persistence.FetchType;
import javax.persistence.GeneratedValue;
import javax.persistence.Id;
import javax.persistence.Inheritance;
import javax.persistence.InheritanceType;
import javax.persistence.JoinColumn;
import javax.persistence.ManyToOne;

/** Dziedziczenie w kilku tabelach: zmiana wielu wierszy naraz wymaga w Hibernate 5 osobnej drogi (lista kluczy). */
@Entity
@Inheritance(strategy = InheritanceType.JOINED)
public abstract class Payment {
    @Id
    @GeneratedValue
    public Long id;

    public BigDecimal amount;

    @ManyToOne(fetch = FetchType.LAZY, optional = false)
    @JoinColumn(name = "customer_id")
    public Customer customer;

    @Entity(name = "CardPayment")
    public static class Card extends Payment {
        public String number;

        protected Card() {}

        public Card(Customer customer, BigDecimal amount, String number) {
            this.customer = customer;
            this.amount = amount;
            this.number = number;
        }
    }

    @Entity(name = "TransferPayment")
    public static class Transfer extends Payment {
        public String iban;

        protected Transfer() {}

        public Transfer(Customer customer, BigDecimal amount, String iban) {
            this.customer = customer;
            this.amount = amount;
            this.iban = iban;
        }
    }
}
