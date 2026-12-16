//! Valor de uma devolução (história 09, S-4): todas as peças de volta, preço e
//! frete inteiros; parte delas, o preço delas e a parte proporcional do frete.
//!
//! O `support` usa para propor e o `orders` para conferir: a mesma conta nos
//! dois lados, em centavos.

/// Uma linha da venda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line<'a> {
    /// Anúncio. Pode se repetir (a mesma peça comum e personalizada).
    pub listing_id: &'a str,
    /// Preço unitário pago, em centavos.
    pub unit_price: i64,
    /// Quantidade comprada.
    pub quantity: u32,
}

/// O resultado da conta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Returned {
    /// Preço das peças escolhidas.
    pub items: i64,
    /// Parte do frete.
    pub freight: i64,
    /// Todas as peças da venda foram escolhidas.
    pub all: bool,
}

impl Returned {
    /// Peças e frete.
    #[must_use]
    pub fn total(self) -> i64 {
        self.items + self.freight
    }
}

/// Calcula o valor das peças escolhidas (`(anúncio, quantidade)`).
///
/// O frete proporcional segue o preço das peças e arredonda o meio centavo a
/// favor de quem comprou. `None` se nada foi escolhido, se a peça não é da
/// venda ou se a quantidade passa da comprada.
///
/// ```
/// use saci_commerce_kit::refund::{Line, amount};
/// let venda = [
///     Line { listing_id: "lst_a", unit_price: 10_000, quantity: 1 },
///     Line { listing_id: "lst_b", unit_price: 5_000, quantity: 1 },
/// ];
/// assert_eq!(amount(&venda, 2_000, &[("lst_b", 1)]).map(|r| r.total()), Some(5_667));
/// ```
#[must_use]
pub fn amount(sale: &[Line<'_>], freight: i64, wanted: &[(&str, u32)]) -> Option<Returned> {
    let mut left: Vec<u32> = sale.iter().map(|l| l.quantity).collect();
    let mut items: i64 = 0;
    for (listing, quantity) in wanted {
        if *quantity == 0 {
            return None;
        }
        let mut missing = *quantity;
        for (line, left) in sale.iter().zip(left.iter_mut()) {
            if line.listing_id != *listing {
                continue;
            }
            let taken = missing.min(*left);
            *left -= taken;
            missing -= taken;
            items += line.unit_price * i64::from(taken);
        }
        if missing > 0 {
            return None;
        }
    }
    if wanted.is_empty() {
        return None;
    }
    let all = left.iter().all(|l| *l == 0);
    let total: i64 = sale
        .iter()
        .map(|l| l.unit_price * i64::from(l.quantity))
        .sum();
    let freight = if all {
        freight
    } else if total <= 0 {
        0
    } else {
        (freight * items * 2 + total) / (total * 2)
    };
    Some(Returned {
        items,
        freight,
        all,
    })
}

#[cfg(test)]
mod tests {
    use super::{Line, amount};

    const SALE: [Line<'static>; 2] = [
        Line {
            listing_id: "lst_a",
            unit_price: 3_333,
            quantity: 2,
        },
        Line {
            listing_id: "lst_b",
            unit_price: 1_000,
            quantity: 1,
        },
    ];

    #[test]
    fn tudo_de_volta_leva_o_frete_inteiro() {
        let r = amount(&SALE, 1_801, &[("lst_a", 2), ("lst_b", 1)]);
        assert_eq!(r.map(|r| (r.total(), r.all)), Some((7_666 + 1_801, true)));
    }

    #[test]
    fn parte_leva_o_frete_proporcional_em_centavos() {
        // 1801 × 3333 ÷ 7666 = 783,03; 1801 × 1000 ÷ 7666 = 234,93.
        assert_eq!(
            amount(&SALE, 1_801, &[("lst_a", 1)]).map(|r| r.freight),
            Some(783)
        );
        assert_eq!(
            amount(&SALE, 1_801, &[("lst_b", 1)]).map(|r| r.freight),
            Some(235)
        );
        // Meio centavo: a favor de quem comprou.
        let meio = [Line {
            listing_id: "x",
            unit_price: 100,
            quantity: 2,
        }];
        assert_eq!(amount(&meio, 101, &[("x", 1)]).map(|r| r.freight), Some(51));
    }

    #[test]
    fn recusa_o_que_nao_e_da_venda() {
        assert_eq!(amount(&SALE, 0, &[]), None);
        assert_eq!(amount(&SALE, 0, &[("lst_a", 0)]), None);
        assert_eq!(amount(&SALE, 0, &[("lst_a", 3)]), None);
        assert_eq!(amount(&SALE, 0, &[("lst_a", 2), ("lst_a", 1)]), None);
        assert_eq!(amount(&SALE, 0, &[("lst_c", 1)]), None);
    }

    #[test]
    fn mesma_peca_em_duas_linhas_e_preco_zero() {
        let duas = [
            Line {
                listing_id: "x",
                unit_price: 100,
                quantity: 1,
            },
            Line {
                listing_id: "x",
                unit_price: 150,
                quantity: 1,
            },
        ];
        assert_eq!(
            amount(&duas, 10, &[("x", 2)]).map(|r| (r.items, r.all)),
            Some((250, true))
        );
        let zero = [Line {
            listing_id: "x",
            unit_price: 0,
            quantity: 2,
        }];
        assert_eq!(
            amount(&zero, 0, &[("x", 1)]).map(super::Returned::total),
            Some(0)
        );
    }
}
