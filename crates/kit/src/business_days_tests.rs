use time::macros::{date, datetime};

use super::*;
use crate::clock::FixedClock;

fn anbima() -> Result<&'static Calendar, String> {
    Calendar::anbima().map_err(|e| e.to_string())
}

/// Páscoa pelo algoritmo de Meeus/Jones/Butcher, para conferir os feriados
/// móveis do arquivo.
#[allow(
    clippy::many_single_char_names,
    reason = "nomes do algoritmo publicado"
)]
fn easter(year: i32) -> Option<Date> {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = u8::try_from((h + l - 7 * m + 114) / 31).ok()?;
    let day = u8::try_from((h + l - 7 * m + 114) % 31 + 1).ok()?;
    Date::from_calendar_date(year, time::Month::try_from(month).ok()?, day).ok()
}

#[test]
fn arquivo_tem_fonte_e_cobre_2026_a_2030() -> Result<(), String> {
    let cal = anbima()?;
    assert_eq!(cal.years(), (2026, 2030));
    assert!(cal.source().contains("anbima.com.br"));
    assert_eq!(cal.copied_at(), "2026-12-10");
    assert!(cal.name().contains("ANBIMA"));
    Ok(())
}

#[test]
fn cada_ano_tem_os_13_feriados_e_os_moveis_batem_com_a_pascoa() -> Result<(), String> {
    let cal = anbima()?;
    for year in 2026..=2030 {
        let list: Vec<Date> = cal.holidays_in(year).collect();
        assert_eq!(list.len(), 13, "{year}");
        let e = easter(year).ok_or("páscoa")?;
        for offset in [-48, -47, -2, 60] {
            assert!(
                list.contains(&(e + Duration::days(offset))),
                "{year} {offset}"
            );
        }
        for (m, d) in [
            (1, 1),
            (4, 21),
            (5, 1),
            (9, 7),
            (10, 12),
            (11, 2),
            (11, 15),
            (11, 20),
            (12, 25),
        ] {
            let fixed = Date::from_calendar_date(
                year,
                time::Month::try_from(m).map_err(|e| e.to_string())?,
                d,
            )
            .map_err(|e| e.to_string())?;
            assert!(list.contains(&fixed), "{fixed}");
        }
    }
    Ok(())
}

#[test]
fn doze_dias_uteis_de_10_12_2026_terminam_em_29_12() -> Result<(), String> {
    let cal = anbima()?;
    assert_eq!(
        cal.add(date!(2026 - 12 - 10), 12),
        Ok(date!(2026 - 12 - 29))
    );
    Ok(())
}

#[test]
fn vespera_de_natal_e_de_ano_novo_contam() -> Result<(), String> {
    let cal = anbima()?;
    assert_eq!(cal.is_business_day(date!(2026 - 12 - 24)), Ok(true));
    assert_eq!(cal.is_business_day(date!(2026 - 12 - 31)), Ok(true));
    assert_eq!(cal.is_business_day(date!(2026 - 12 - 25)), Ok(false));
    assert_eq!(cal.add(date!(2026 - 12 - 23), 1), Ok(date!(2026 - 12 - 24)));
    assert_eq!(cal.add(date!(2026 - 12 - 30), 1), Ok(date!(2026 - 12 - 31)));
    Ok(())
}

#[test]
fn pagar_na_sexta_comeca_a_contar_na_segunda() -> Result<(), String> {
    let cal = anbima()?;
    // 11/12/2026 é sexta-feira.
    assert_eq!(cal.add(date!(2026 - 12 - 11), 1), Ok(date!(2026 - 12 - 14)));
    // Sexta às 22h em Brasília já é sábado em UTC: o dia que vale é o de Brasília.
    let friday_night = datetime!(2026-12-12 01:00 UTC);
    assert_eq!(
        cal.add_to_instant(friday_night, 1),
        Ok(datetime!(2026-12-15 01:00 UTC))
    );
    Ok(())
}

#[test]
fn carnaval_e_feriado_emendado_pulam() -> Result<(), String> {
    let cal = anbima()?;
    // Sexta, 05/02/2027: o Carnaval é 08 e 09/02, então o próximo dia útil é 10/02.
    assert_eq!(cal.add(date!(2027 - 02 - 05), 1), Ok(date!(2027 - 02 - 10)));
    // Quinta, 19/11/2026 → sexta 20/11 (Consciência Negra) → segunda 23/11.
    assert_eq!(cal.add(date!(2026 - 11 - 19), 1), Ok(date!(2026 - 11 - 23)));
    Ok(())
}

#[test]
fn zero_dias_e_o_proprio_dia_e_virada_de_ano() -> Result<(), String> {
    let cal = anbima()?;
    assert_eq!(cal.add(date!(2026 - 12 - 26), 0), Ok(date!(2026 - 12 - 26)));
    // 31/12/2026 (quinta) + 1: 01/01 é feriado, então 04/01/2027 (segunda).
    assert_eq!(cal.add(date!(2026 - 12 - 31), 1), Ok(date!(2027 - 01 - 04)));
    Ok(())
}

#[test]
fn ano_fora_do_arquivo_e_erro() -> Result<(), String> {
    let cal = anbima()?;
    assert_eq!(
        cal.add(date!(2030 - 12 - 30), 5),
        Err(CalendarError::YearNotCovered(2031))
    );
    assert_eq!(
        cal.add(date!(2025 - 12 - 30), 1),
        Err(CalendarError::YearNotCovered(2025))
    );
    assert_eq!(
        cal.is_business_day(date!(2031 - 01 - 02)),
        Err(CalendarError::YearNotCovered(2031))
    );
    Ok(())
}

#[test]
fn prazo_pelo_relogio() -> Result<(), String> {
    let cal = anbima()?;
    // 10/12/2026 12:00 UTC.
    let clock = FixedClock::at(1_796_904_000);
    assert_eq!(
        cal.deadline(&clock, 12),
        Ok(datetime!(2026-12-29 12:00 UTC))
    );
    Ok(())
}

#[test]
fn carga_recusa_arquivo_incoerente() {
    let base = |holidays: &str, years: (i32, i32)| {
        format!(
            r#"{{"calendar":"t","source":"s","copied_at":"2026-12-10","first_year":{},"last_year":{},"holidays":[{holidays}]}}"#,
            years.0, years.1
        )
    };
    let one = r#"{"date":"2026-01-01","name":"Ano novo"}"#;
    assert!(Calendar::parse(&base(one, (2026, 2026))).is_ok());
    let cases = [
        base(r#"{"date":"2026-02-30","name":"x"}"#, (2026, 2026)),
        base(r#"{"date":"2027-01-01","name":"x"}"#, (2026, 2026)),
        base(&format!("{one},{one}"), (2026, 2026)),
        base(one, (2026, 2027)),
        base(r#"{"date":"2026-01-01","name":" "}"#, (2026, 2026)),
        base(one, (2027, 2026)),
        base(r#"{"date":"2026-1-01","name":"x"}"#, (2026, 2026)),
        r#"{"calendar":"t","source":"","copied_at":"2026-12-10","first_year":2026,"last_year":2026,"holidays":[]}"#.into(),
        r#"{"calendar":"t","source":"s","copied_at":"ontem","first_year":2026,"last_year":2026,"holidays":[]}"#.into(),
        r#"{"calendar":"t","source":"s","copied_at":"2026-12-10","first_year":2026,"last_year":2026,"holidays":[],"extra":1}"#.into(),
    ];
    for case in cases {
        assert!(
            matches!(Calendar::parse(&case), Err(CalendarError::Invalid(_))),
            "{case}"
        );
    }
}
