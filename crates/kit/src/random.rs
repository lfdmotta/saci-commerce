//! Números aleatórios do gerador do sistema, para o que não pode ser adivinhado.

use aws_lc_rs::rand::{SecureRandom, SystemRandom};

use crate::Problem;
use crate::problem::unavailable;

/// Oito dígitos decimais aleatórios (de `0` a `99_999_999`), sem viés.
///
/// ```
/// assert!(saci_commerce_kit::random::eight_digits()? < 100_000_000);
/// # Ok::<(), saci_commerce_kit::Problem>(())
/// ```
///
/// # Errors
/// `service-unavailable` se o sistema não tiver entropia.
pub fn eight_digits() -> Result<u32, Problem> {
    const RANGE: u32 = 100_000_000;
    // Acima do maior múltiplo, o resto favoreceria os números baixos.
    const LIMIT: u32 = u32::MAX - u32::MAX % RANGE;
    let rng = SystemRandom::new();
    loop {
        let mut bytes = [0u8; 4];
        rng.fill(&mut bytes).map_err(|e| unavailable(&e))?;
        let n = u32::from_le_bytes(bytes);
        if n < LIMIT {
            return Ok(n % RANGE);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    #[test]
    fn varia_e_fica_na_faixa() -> Result<(), crate::Problem> {
        let mut seen = HashSet::new();
        for _ in 0..200 {
            let n = super::eight_digits()?;
            assert!(n < 100_000_000);
            seen.insert(n);
        }
        assert!(seen.len() > 190);
        Ok(())
    }
}
