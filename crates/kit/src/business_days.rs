//! Dias úteis pelo calendário da ANBIMA (feriados nacionais).
//!
//! Prazos que viram compromisso com quem compra (produção, postagem, previsão
//! de entrega) contam dias úteis: pulam sábados, domingos e os feriados
//! nacionais da ANBIMA. 24/12 e 31/12 contam.
//!
//! Os feriados ficam em `crates/kit/data/anbima-feriados.json`, copiados da
//! ANBIMA com a fonte e a data da cópia. Um ano fora do arquivo é erro, nunca
//! um palpite: o arquivo precisa ser atualizado antes de o prazo chegar lá.
//!
//! A contagem começa no dia útil seguinte ao do evento (pagar numa sexta-feira
//! conta a partir de segunda), e o dia do evento é o do horário de Brasília.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::LazyLock;

use serde::Deserialize;
use time::{Date, Duration, OffsetDateTime, UtcOffset, Weekday};

use crate::clock::Clock;

/// O arquivo de feriados versionado.
const ANBIMA: &str = include_str!("../data/anbima-feriados.json");

/// Brasília (sem horário de verão desde 2019).
pub const BRASILIA: UtcOffset = match UtcOffset::from_hms(-3, 0, 0) {
    Ok(offset) => offset,
    Err(_) => UtcOffset::UTC,
};

/// Falha do calendário.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarError {
    /// O arquivo de feriados está malformado ou incoerente.
    Invalid(String),
    /// A conta passou de um ano que o arquivo não cobre.
    YearNotCovered(i32),
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "calendário de feriados inválido: {why}"),
            Self::YearNotCovered(year) => {
                write!(f, "o calendário de feriados não cobre o ano {year}")
            }
        }
    }
}

impl std::error::Error for CalendarError {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    calendar: String,
    source: String,
    copied_at: String,
    first_year: i32,
    last_year: i32,
    holidays: Vec<Holiday>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Holiday {
    date: String,
    name: String,
}

/// Um calendário de dias úteis, com os anos que ele cobre.
#[derive(Debug, Clone)]
pub struct Calendar {
    name: String,
    source: String,
    copied_at: String,
    first_year: i32,
    last_year: i32,
    holidays: BTreeSet<Date>,
}

static ANBIMA_CALENDAR: LazyLock<Result<Calendar, CalendarError>> =
    LazyLock::new(|| Calendar::parse(ANBIMA));

/// Converte `AAAA-MM-DD` em data.
fn parse_date(text: &str) -> Option<Date> {
    let mut parts = text.split('-');
    let year = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    if parts.next().is_some() || text.len() != 10 {
        return None;
    }
    Date::from_calendar_date(year, time::Month::try_from(month).ok()?, day).ok()
}

impl Calendar {
    /// O calendário da ANBIMA embutido no binário.
    ///
    /// # Errors
    /// Se o arquivo versionado for inválido (o teste do `kit` garante que não é).
    pub fn anbima() -> Result<&'static Self, CalendarError> {
        ANBIMA_CALENDAR.as_ref().map_err(Clone::clone)
    }

    /// Carrega um calendário de um arquivo no formato de `anbima-feriados.json`.
    ///
    /// Recusa data inválida ou repetida, feriado fora dos anos declarados,
    /// ano declarado sem nenhum feriado, nome vazio e falta da fonte ou da data
    /// da cópia.
    ///
    /// # Errors
    /// [`CalendarError::Invalid`] com o motivo.
    pub fn parse(json: &str) -> Result<Self, CalendarError> {
        let file: File =
            serde_json::from_str(json).map_err(|e| CalendarError::Invalid(e.to_string()))?;
        if file.source.trim().is_empty() || parse_date(&file.copied_at).is_none() {
            return Err(CalendarError::Invalid(
                "faltam a fonte ou a data da cópia".into(),
            ));
        }
        if file.first_year > file.last_year {
            return Err(CalendarError::Invalid("anos fora de ordem".into()));
        }
        let mut holidays = BTreeSet::new();
        for h in &file.holidays {
            let date = parse_date(&h.date)
                .ok_or_else(|| CalendarError::Invalid(format!("data inválida: {}", h.date)))?;
            if !(file.first_year..=file.last_year).contains(&date.year()) {
                return Err(CalendarError::Invalid(format!(
                    "{} fora dos anos do arquivo",
                    h.date
                )));
            }
            if h.name.trim().is_empty() {
                return Err(CalendarError::Invalid(format!("{} sem nome", h.date)));
            }
            if !holidays.insert(date) {
                return Err(CalendarError::Invalid(format!("{} repetida", h.date)));
            }
        }
        for year in file.first_year..=file.last_year {
            if !holidays.iter().any(|d| d.year() == year) {
                return Err(CalendarError::Invalid(format!("{year} sem feriados")));
            }
        }
        Ok(Self {
            name: file.calendar,
            source: file.source,
            copied_at: file.copied_at,
            first_year: file.first_year,
            last_year: file.last_year,
            holidays,
        })
    }

    /// Nome do calendário.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// De onde os feriados foram copiados.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Quando foram copiados (`AAAA-MM-DD`).
    #[must_use]
    pub fn copied_at(&self) -> &str {
        &self.copied_at
    }

    /// Os anos cobertos, inclusive.
    #[must_use]
    pub fn years(&self) -> (i32, i32) {
        (self.first_year, self.last_year)
    }

    /// Os feriados de um ano, em ordem.
    pub fn holidays_in(&self, year: i32) -> impl Iterator<Item = Date> + '_ {
        self.holidays
            .iter()
            .copied()
            .filter(move |d| d.year() == year)
    }

    /// Diz se a data é dia útil.
    ///
    /// # Errors
    /// [`CalendarError::YearNotCovered`] fora dos anos do arquivo.
    pub fn is_business_day(&self, date: Date) -> Result<bool, CalendarError> {
        if !(self.first_year..=self.last_year).contains(&date.year()) {
            return Err(CalendarError::YearNotCovered(date.year()));
        }
        Ok(
            !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
                && !self.holidays.contains(&date),
        )
    }

    /// Soma `days` dias úteis a `from`. O dia `from` não conta; com zero dias,
    /// a resposta é o próprio `from`.
    ///
    /// # Errors
    /// [`CalendarError::YearNotCovered`] se a contagem passar dos anos do
    /// arquivo (ou começar fora deles).
    pub fn add(&self, from: Date, days: u32) -> Result<Date, CalendarError> {
        if !(self.first_year..=self.last_year).contains(&from.year()) {
            return Err(CalendarError::YearNotCovered(from.year()));
        }
        let mut date = from;
        let mut left = days;
        while left > 0 {
            date = date
                .next_day()
                .ok_or(CalendarError::YearNotCovered(date.year()))?;
            if self.is_business_day(date)? {
                left -= 1;
            }
        }
        Ok(date)
    }

    /// Soma dias úteis a um instante: conta pelo dia de Brasília e mantém a
    /// hora do instante.
    ///
    /// # Errors
    /// [`CalendarError::YearNotCovered`] como em [`Calendar::add`].
    pub fn add_to_instant(
        &self,
        at: OffsetDateTime,
        days: u32,
    ) -> Result<OffsetDateTime, CalendarError> {
        let local = at.to_offset(BRASILIA).date();
        let end = self.add(local, days)?;
        Ok(at + Duration::days(i64::from(end.to_julian_day() - local.to_julian_day())))
    }

    /// Prazo de `days` dias úteis a partir de agora.
    ///
    /// # Errors
    /// [`CalendarError::YearNotCovered`] como em [`Calendar::add`].
    pub fn deadline(&self, clock: &dyn Clock, days: u32) -> Result<OffsetDateTime, CalendarError> {
        self.add_to_instant(clock.now(), days)
    }
}

#[cfg(test)]
#[path = "business_days_tests.rs"]
mod tests;
