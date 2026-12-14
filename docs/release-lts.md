# Preparação da v2.0.0 LTS

A versão estável vira a atualização oferecida também às instalações da v1. Antes de publicar, confira a matriz abaixo com o commit e os pacotes que serão distribuídos. Use conexões de teste para os cenários de banco. Registre no PR o sistema, o pacote, o resultado e o log de cada validação manual.

## Preparar o rascunho

1. Na branch candidata, execute **Release v2** com `package_only=true` e `native_acceptance=true`. O ensaio publica artefatos do Actions, usa assinatura ad-hoc no DMG e testa a janela, o editor e os cofres dos runners de macOS e Windows.
2. Revise as evidências abaixo e confirme que o CI passou para o commit candidato. Depois do merge, rode o mesmo workflow na `main`, com `package_only=false` e `draft=true`. Com `notarize_macos=false`, o DMG publicado no GitHub leva assinatura ad-hoc e manifesto Ed25519. O Gatekeeper pode pedir autorização adicional na primeira abertura. [Orientações da Apple](https://support.apple.com/pt-br/102445)
3. Confira os cinco pacotes do rascunho, seus manifestos `.sha256` e as assinaturas `.sha256.sig`. Rode a migração em instalação descartável, com a chave pública oficial e os artefatos do rascunho disponíveis ao ambiente de teste.
4. Após o aceite, promova o rascunho a **Latest** no GitHub. Mantenha o pacote ponte e o pacote Linux portátil na mesma release. Ambos são necessários para atualizar instalações da v1.

Configure `MYGUI_RELEASE_PUBLIC_KEY` nas variáveis do repositório com os 32 bytes da chave Ed25519 em hexadecimal minúsculo. O secret `MYGUI_RELEASE_PRIVATE_KEY` recebe o PEM correspondente. A chave pública fica no binário portátil e no código da ponte. As versões da v1 validam o SHA-256 do pacote ponte pelo mecanismo existente. A ponte usa a chave embutida para validar a assinatura e o SHA-256 do pacote nativo antes de instalá-lo.

Com `draft=false`, o job **Repositório apt** publica o `.deb` no repositório apt do GitHub Pages. Um rascunho entra no repositório quando é publicado no GitHub. A chave GPG, os secrets e a ativação do Pages estão em [Repositório apt](repositorio-apt.md).

Para publicar um DMG notarizado, use `notarize_macos=true` e configure os secrets `MACOS_SIGN_P12` (Developer ID Application em PKCS#12 codificado em base64), `MACOS_SIGN_PASSWORD` e `MACOS_NOTARY_KEY` (conteúdo da chave App Store Connect em PEM). Configure as variáveis `MACOS_SIGN_ID`, `MACOS_NOTARY_KEY_ID` e `MACOS_NOTARY_ISSUER`. Nessa modalidade, o job exige assinatura, notarização e ticket verificável antes de publicar. O manifesto do MSI é assinado pelo projeto com Ed25519. O MSI do ensaio não usa Authenticode.

A chave Ed25519 do projeto está cadastrada no GitHub Actions. A assinatura de teste foi verificada com a chave pública cadastrada. O cadastro da equipe no Apple Developer está pendente. Depois do cadastro, use uma chave de equipe do App Store Connect para a notarização. [Documentação da Apple](https://developer.apple.com/documentation/appstoreconnectapi/creating-api-keys-for-app-store-connect-api)

## Matriz de aceite

| Área | Roteiro |
| --- | --- |
| Instalação e ciclo da janela | Linux x86_64 (.deb e portátil), macOS Apple Silicon (DMG) e Windows x64 (MSI). Abra pelo menu e pelo executável, abra de novo e confira instância única, ícone e foco. Feche a última janela e confirme que o app e seus filhos saíram. Atualize sobre uma instalação de teste e confira a persistência. |
| Migração e volta (#47) | Em Linux, instale cada v1 (1.0.0, 1.7.1 e última 1.x). Prepare duas abas com conexão, banco e SQL distintos, histórico e marcador de aba fixa. Clique em **Atualizar**. Confira abas, histórico, `~/.myclirc`, atalho e encerramento do Chrome e Python. Repita com binário que sai com erro, confira a volta automática e teste `my --v1`. Teste a limpeza do backup depois dos sete dias em um perfil descartável. |
| Linha de comando (#46) | No Linux, valide `my`, `my -g alias`, `my nome banco`, `my -m`, `my -a` e `my -l`, incluindo logs e DBeaver. No Windows e macOS, abra o app pelo instalador e teste as opções do binário nativo. |
| Conexões e cofre (#22, #46) | No formulário, crie, edite, teste e remova uma conexão. Em cada cofre nativo, grave uma senha sintética, verifique a URL do alias sem senha e reconecte após reiniciar. No Linux, teste **Mover senhas para o cofre** e o aviso numa sessão sem Secret Service. Confirme senha pedida de novo em 1045, bancos independentes por aba, opções TLS e reconexão após interromper e recuperar o acesso. Valide que uma escrita interrompida nunca é repetida. |
| SSH (#29) | Use um alias em `~/.ssh/config` com dois saltos em `ProxyJump`. Conecte e consulte o banco de teste, derrube o último salto e confirme recuperação. Use chave com frase desbloqueada no agente. Ao fechar, confira que não sobraram os processos SSH do teste. |
| Editor, sessão e histórico (#46) | Exercite Ctrl+Enter, F5, Ctrl+Shift+Enter, Ctrl+Shift+F e Ctrl+Z, Ctrl+/, Esc, autocomplete, seleção, comandos perigosos e limites de linhas. Teste SQL com linhas vazias, comentários, `DELIMITER` e `BEGIN NOT ATOMIC`. Cubra navegação de abas, reabertura, restauração de estado, histórico, atalhos, tema e editor com mais de 300 mil caracteres. |
| Grade, edição e objetos (#46) | Teste múltiplos resultados, registro, vertical, cópia, CSV e navegação progressiva. Edite, insira, descarte e salve, incluindo NULL/DEFAULT, conflito entre duas sessões e tabela sem chave primária. Abra Estrutura e Índices, crie um índice no fixture. Navegue uma FK, volte preservando seleção, e teste a confirmação com alterações pendentes. |
| Plano (#74) | Use MySQL e MariaDB com JOIN, subconsulta, `DATE(coluna)` e índice. Percorra Diagrama, Árvore, Tabela, JSON, diagnósticos, sugestões e avisos. Teste zoom, minimapa, tooltip, duplo clique, exportação SVG e cancelamento da medição. Na sugestão, abra uma aba, copie o SQL e confira a exigência de confirmação para a medição. Na análise com IA, confira que o contexto contém somente SQL, plano estimado, avisos permitidos e metadados. |
| Atualizador e rollback (#28, #46) | Atualização automática na instalação portátil do Linux. Verifique pacote íntegro, assinatura ausente/inválida, arquivo adulterado, estado persistido e rollback. Instalações por DEB, DMG ou MSI usam o botão de download para abrir a release e atualizar pelo pacote do sistema. Com o repositório apt configurado, o botão mostra e copia `sudo apt update && sudo apt upgrade`. |
| Ambientes e desempenho (#46) | Execute o [roteiro de máquinas](../poc/gpui/README.md#roteiro-da-matriz-de-máquinas-43) com Wayland, X11, VM sem GPU e acesso remoto. Use o harness de grade com 100 mil linhas e 50 colunas para anotar primeiro quadro, RSS/PSS e percentis de rolagem. |

## Evidências do ensaio

- A CI cobriu Python, JavaScript, Rust, MySQL 8.0 e 8.4, MariaDB 10.11 e 11.4.
- O ensaio gerou os cinco pacotes. No Linux, o DEB extraído trouxe o executável, ícone e atalho. No macOS, o CI montou o DMG ad-hoc e executou o app com `--version`. No Windows, instalou o MSI, verificou a versão e desinstalou.
- Os cinco manifestos foram conferidos e assinados com uma chave descartável. O teste também rejeitou a chave pública incompatível.
- Chrome real e binário GPUI passaram pelo clique de atualização nas três versões da v1. O serviço de download foi substituído por arquivos locais com assinatura descartável. A janela restaurou o SQL das duas abas e encerrou o Chrome e o servidor Python. A volta após falha também foi coberta pelos testes de processo da ponte.
- O teste `consulta_via_proxyjump_e_fecha_o_tunel` conectou a um banco descartável com três serviços OpenSSH (dois saltos e o destino), executou uma consulta e conferiu que a sessão perdeu o túnel após o encerramento. Há um teste adicional de regressão para os processos intermediários no Linux.
- Em uma sessão Linux isolada do D-Bus, a janela moveu uma senha fictícia para o Secret Service pelo comando da paleta. O alias permaneceu no `~/.myclirc` com a URL sem senha.
- Em macOS arm64 e Windows x64, o binário de teste abriu a janela, validou o SQL do editor, gravou, leu e removeu uma credencial fictícia no cofre nativo e encerrou ao fechar a última janela. [Aceite nos runners](https://github.com/JoaoVitorMirandaBandeira/mycli-gui/actions/runs/48855227355)
- No Ubuntu 26.04.1, em uma sessão GNOME Wayland com o app via XWayland, o build `dev` do commit `ad133fd` abriu o Plano de Execução de um JOIN no MySQL 8.4.11. **Exportar SVG** abriu o diálogo nativo com `plano.svg` sugerido. O diálogo salvou o arquivo com o nome escolhido, `Plano de teste – junção.svg`, e a leitura do XML confirmou um elemento raiz SVG e os rótulos das duas tabelas do plano. Em uma segunda tentativa, fechar o diálogo antes de salvar deixou a pasta sem novos arquivos (#74).
- Em uma VM KVM com Debian 12, X11 e Mesa Lavapipe, o DEB instalado abriu sem GPU. O cliente recebeu a imagem da janela por VNC via SSH e enviou Alt+F4. O processo encerrou na VM. Em outra abertura no mesmo ambiente, a janela X11 apareceu em 98 ms. Após três segundos, o processo usava 176,9 MiB de RSS e 155,0 MiB de PSS. A primeira medida é até a janela aparecer no X11, com a VM aquecida.
- Medição de uma amostra Linux/Wayland com MySQL 8.4 e build `dist` com harness:

| Renderização | Abertura | RSS ocioso | 100 mil × 50 | RSS da grade | p50 / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| GPU | 435,4 ms | 156,7 MiB | 105,9 ms até o primeiro quadro | 168,8 MiB | 16,8 / 38,1 ms |
| Mesa Lavapipe | 446,3 ms | 149,2 MiB | 141,8 ms até o primeiro quadro | 158,5 MiB | 16,7 / 17,2 ms |

Os testes dos runners cobrem a janela e a API do cofre. O fluxo pelo formulário de conexão e o comportamento em outros tipos de acesso remoto continuam na matriz. A medição em Wayland ficou acima das metas de 300 ms na abertura e 100 MB em repouso da #43. A grade ultrapassou 150 MiB nos dois modos. O túnel usa chaves do OpenSSH ou do agente. A frase da chave SSH ainda não tem fluxo pelo cofre do aplicativo.
