# Segurança do saci-commerce

Este documento registra os testes de segurança por história. Os controles gerais estão na proposta de cada história e no `saci-sume`.

## Personalização (história 08, tarefa 72)

Todos rodam no CI (`.github/workflows/ci.yml`).

| Frente | Teste | Resultado |
| --- | --- | --- |
| `cus_` de outra conta e comprovante adivinhado | `orders-api` `customization_api_tests::comprovante_errado_ou_outra_conta_da_404` | 404, sem dizer que existe |
| Imagem e comanda de outra vitrine, vitrine sem a seção pedidos | `outra_vitrine_ou_sem_a_secao_pedidos_nao_ve`, `imagem_da_venda_so_da_dona_e_ate_90_dias_da_entrega`, `comanda_sem_conversa_nem_quem_comprou_uma_por_versao` | 404 ou 403 |
| Papel interno do assistant | `customization_order_tests::o_papel_do_assistant_so_alcanca_as_operacoes_dele` | Só as operações dele |
| Endereço assinado adulterado | `dev-server` `security_tests::envio_assinado_adulterado_e_recusado`: assinatura trocada, outro envio com a mesma assinatura e prazo estendido | 403 |
| Reenvio com outro SHA-256 | `security_tests::arquivo_trocado_e_recusado_pela_esteira` | O `PUT` local confere o corpo com o cabeçalho; a esteira confere tamanho e hash do envio e recusa como `unreadable` |
| Envio acima de 15 MB | `security_tests::envio_acima_de_15_mb_nem_e_assinado` e `media-api` `recusas_na_criacao` | `content-too-large`, sem endereço assinado |
| Envio de outra conversa | `media-api` `envio_de_outra_conversa_e_404` | 404 |
| Arquivos hostis (tarefas 11 a 13) | `media-decoder`: tipo trocado, PNG quebrado, WebP, cabeçalho de 60.000 px (`bomba_de_60000_px_recusada_sem_decodificar`), QR Code com contato; processo isolado com teto de memória e tempo | Recusados, sem erro 500 |
| Bomba de descompressão em PNG | `worker::bomba_de_descompressao_dentro_dos_tetos` (4.000 × 4.000 px transparentes em poucos KB: processa e sai no tamanho certo) e `bomba_acima_do_teto_recusada` | Dentro do teto passa; acima, recusada antes de decodificar |
| Segredos | `ci/check-secrets.sh` | Nenhum achado |
| CPF e telefone | `ci/check-personal-data.mjs` com `ci/telefones-ficticios.txt` | Nenhum achado |
| Dependências | `cargo audit` (`.cargo/audit.toml`) e `cargo deny check` (`deny.toml`) | Passam. O `ecdsa` retirado foi atualizado (0.17.0 para 0.17.1). Uma exceção: RUSTSEC-2023-0071 (Marvin, no `rsa`, sem versão corrigida). O `rsa` só assina as URLs do CloudFront e não decifra nada; a troca fica na P-49 da história 08 |

Os limites sem conta e por IP da personalização ficam no `saci-assistant` (`docs/seguranca.md` de lá).
