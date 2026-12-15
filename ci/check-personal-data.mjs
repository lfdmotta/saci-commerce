#!/usr/bin/env node
// Varredura de dados pessoais nos arquivos versionados (ou nos passados como
// argumento): reprova CPF com dígitos verificadores válidos e telefone
// celular brasileiro escrito por extenso que não esteja na lista de números
// fictícios (ci/telefones-ficticios.txt). Os testes montam o CPF válido em
// tempo de execução, e os telefones de exemplo usam DDD 00 ou estão na lista.
//
//   node ci/check-personal-data.mjs            # arquivos do git
//   node ci/check-personal-data.mjs <arquivo>  # só estes
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const BINARY = /\.(png|jpe?g|webp|gif|ico|pdf|woff2?|ttf|lock)$/i

/** Confere os dois dígitos verificadores de um CPF de 11 dígitos. */
export function validCpf(digits) {
  if (!/^\d{11}$/.test(digits) || /^(\d)\1{10}$/.test(digits)) return false
  for (const n of [9, 10]) {
    let sum = 0
    for (let i = 0; i < n; i++) sum += Number(digits[i]) * (n + 1 - i)
    if (((sum * 10) % 11) % 10 !== Number(digits[n])) return false
  }
  return true
}

// CPF com ou sem pontuação, fora de uma sequência maior de dígitos.
const CPF = /(?<![\d.])(\d{3})\.?(\d{3})\.?(\d{3})-?(\d{2})(?![\d])/g
// Celular escrito por extenso: (85) 98888-7777, 85 98888-7777, +55 85 98888-7777,
// +5585988887777. Sequências de 11 dígitos sem nada disso são ids, não telefones.
const PHONE = /(?:\+55\s?\(?([1-9]\d)\)?\s?(9\d{4})-?(\d{4})|\(([1-9]\d)\)\s?(9\d{4})-?(\d{4})|(?<![\d+])([1-9]\d)\s(9\d{4})-(\d{4}))(?!\d)/g

function allowed() {
  const file = path.join(here, 'telefones-ficticios.txt')
  if (!fs.existsSync(file)) return new Set()
  return new Set(
    fs.readFileSync(file, 'utf8').split(/\r?\n/).map((l) => l.replace(/#.*/, '').replace(/\D/g, '')).filter(Boolean),
  )
}

/** Os achados de um texto: `[tipo, trecho]`. */
export function scan(text, fictitious = allowed()) {
  const found = []
  for (const m of text.matchAll(CPF)) {
    if (validCpf(m.slice(1, 5).join(''))) found.push(['CPF válido', m[0]])
  }
  for (const m of text.matchAll(PHONE)) {
    const number = m.slice(1).filter(Boolean).join('')
    if (!fictitious.has(number)) found.push(['telefone', m[0]])
  }
  return found
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const files = process.argv.length > 2
    ? process.argv.slice(2)
    : execFileSync('git', ['ls-files'], { encoding: 'utf8' }).split('\n').filter(Boolean)
  const fictitious = allowed()
  let bad = 0
  for (const f of files) {
    if (BINARY.test(f) || !fs.existsSync(f) || !fs.statSync(f).isFile()) continue
    for (const [kind, text] of scan(fs.readFileSync(f, 'utf8'), fictitious)) {
      console.error(`${kind} em ${f}: ${text}`)
      bad++
    }
  }
  if (bad === 0) console.log('Nenhum CPF válido nem telefone fora da lista de fictícios.')
  process.exit(bad === 0 ? 0 : 1)
}
