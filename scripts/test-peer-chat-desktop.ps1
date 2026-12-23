param([Parameter(Mandatory)][string]$Exe,[Parameter(Mandatory)][string]$Evidence,[ValidateRange(1,100)][int]$Samples=62,[switch]$Smoke,[switch]$SendFixture,[switch]$Continuity,[string]$MigrationFixture,[switch]$Background,[switch]$Drafts,[string]$DraftDormantFixture,[switch]$ContactFlow,[switch]$Unicode,[switch]$Attachments,[string]$AttachmentPreviousExe,[switch]$AttachmentLegacySeed,[string]$AttachmentLegacyEvidence,[switch]$Groups,[switch]$GroupLegacySeed,[string]$GroupLegacyEvidence,[switch]$GroupResumePending,[switch]$GroupLegacyRefusal,[switch]$GroupFiles,[switch]$GroupFileSeedV5,[string]$GroupFileV5Evidence,[string]$GroupFileV6Refusal,[switch]$GroupFileMixedV5,[switch]$GroupFileMembership,[switch]$Channels,[switch]$ChannelMixedV6,[switch]$ChannelFileResume,[switch]$Revisions,[switch]$RevisionMixedV7,[switch]$RevisionRollover,[switch]$RevisionRoomsOnly,[switch]$ContextualIdentity,[switch]$ContextualFresh,[switch]$ContextualRooms,[switch]$ContextualPairDiagnostic,[switch]$ContextualDeviceAdvance,[ValidateSet("staged","reply","locators","lapsed")][string]$ContextualAdvanceExpiry,[switch]$ContextualRecoveryCheckpoint,[switch]$ContextualLoad,[switch]$ContextualMixedV8,[switch]$ContextualSeedV8,[string]$ContextualResumeV8,[switch]$ContextualInterruptV8,[switch]$ContextualPrivacy,[switch]$ContextualLegacyContinuity,[switch]$ContextualRenewal,[switch]$ContextualLegacyPeerV8,[switch]$ContextualDecline,[switch]$OlmCompatibility,[switch]$FileRecovery,[switch]$ContextualDisclosureOnly,[switch]$ConversationWorkspace,[switch]$UnreadNavigation,[switch]$ReadingPreviousImage,[switch]$ReadingOverflowCase,[switch]$LocalSearch,[switch]$LocalSearchReview,[switch]$DirectProgressClose,[switch]$DirectCloseStage,[switch]$MessageReplies,[switch]$RepliesPreviousImage,[ValidateSet("direct","rooms","cards","room-revision","room-export")][string]$RepliesCase,[switch]$MessageReactions,[switch]$ReactionsPreviousImage,[ValidateSet("direct","rooms","offline")][string]$ReactionsCase,[switch]$MessageForwarding,[switch]$ForwardingPreviousImage,[switch]$ForwardingCleanupOnly,[switch]$ImageViewing,[switch]$ImageViewingPrevious,[switch]$ConversationFiles,[switch]$ConversationFilesLegacy,[switch]$ConversationFilesHistorical,[switch]$ConversationFilesVisibility,[switch]$Notifications,[switch]$NotificationsPrevious,[switch]$NotificationsWorkspace,[switch]$NotificationsAdapter,[switch]$AccountRecovery,[string]$RecoveryDhtReady,[switch]$AccountRecoveryRooms,[switch]$AccountRecoveryMemberRooms,[switch]$AccountRecoveryLegacyRooms,[switch]$AccountRecoveryEarlyTarget)
$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
$repo=Split-Path $PSScriptRoot -Parent;$Evidence=[IO.Path]::GetFullPath($Evidence);$Exe=[IO.Path]::GetFullPath($Exe)
if($OlmCompatibility -and (!$Background -or $Samples -ne 1 -or $ContextualIdentity -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupFiles -or $Channels -or $Revisions)){throw 'Run the disposable Olm bridge separately'}
if($FileRecovery -and (!$Background -or $Samples -notin @(1,62) -or $OlmCompatibility -or $ContextualIdentity -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupFiles -or $Channels -or $Revisions)){throw 'Run disposable file recovery separately'}
if($SendFixture -and ($Smoke -or $Continuity -or $MigrationFixture)){throw 'Isolated send fixture preparation only'}
if($Drafts -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture)){throw 'Protected drafts use the background isolated public mode'}
if($DraftDormantFixture -and !$Drafts){throw 'Dormant fixture requires isolated background drafts'}
if($ContactFlow -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $DraftDormantFixture)){throw 'Contact flow uses the isolated background public mode'}
if($Unicode -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $DraftDormantFixture -or $ContactFlow)){throw 'Unicode uses the isolated background public mode'}
if($Attachments -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode)){throw 'Attachments use the isolated background public mode'}
if($Groups -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments)){throw 'Groups use the isolated background public mode'}
if(($GroupLegacySeed -or $GroupLegacyEvidence) -and (!$Groups -or $Samples -ne 1 -or ($GroupLegacySeed -and $GroupLegacyEvidence))){throw 'Use one isolated disposable groups migration mode'}
if($GroupResumePending -and !$GroupLegacyEvidence){throw 'Pending readback requires the original disposable v4 seed'}
if($GroupLegacyRefusal -and !$GroupResumePending){throw 'Old-image refusal requires a checked, retained v5 Pending profile'}
if($GroupFiles -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupLegacySeed -or $GroupLegacyEvidence)){throw 'Group files use the isolated background public mode'}
if(($GroupFileSeedV5 -or $GroupFileV5Evidence) -and (!$GroupFiles -or $Samples -ne 1 -or ($GroupFileSeedV5 -and $GroupFileV5Evidence))){throw 'Use one disposable group-file migration mode'}
if($GroupFileV6Refusal -and (!$GroupFileV5Evidence -or $GroupFileSeedV5)){throw 'Old-image refusal requires a converted disposable v5 seed'}
if($GroupFileMixedV5 -and (!$GroupFiles -or $Samples -ne 1 -or $GroupFileSeedV5 -or $GroupFileV5Evidence -or $GroupFileV6Refusal)){throw 'Use one disposable mixed-version group-file mode'}
if($GroupFileMembership -and (!$GroupFiles -or $Samples -ne 1 -or $GroupFileSeedV5 -or $GroupFileV5Evidence -or $GroupFileV6Refusal -or $GroupFileMixedV5)){throw 'Use one disposable group-file membership mode'}
if($Channels -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupFiles)){throw 'Channels use the isolated background public mode'}
if($ChannelMixedV6 -and (!$Channels -or $Samples -ne 1)){throw 'Run the disposable channel compatibility case separately'}
if($ChannelFileResume -and (!$Channels -or $Samples -ne 1 -or $ChannelMixedV6)){throw 'Run the disposable channel file resume case separately'}
if($Revisions -and (!$Background -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupFiles -or $Channels)){throw 'Revisions use the isolated background public mode'}
if($RevisionMixedV7 -and (!$Revisions -or $Samples -ne 1)){throw 'Run the disposable v7 compatibility case separately'}
if($RevisionRollover -and (!$Revisions -or $Samples -ne 1 -or $RevisionMixedV7)){throw 'Run the channel revision rollover case separately'}
if($RevisionRoomsOnly -and (!$Revisions -or $Samples -ne 1 -or $RevisionMixedV7 -or $RevisionRollover)){throw 'Run the diagnostic group and channel case separately'}
if($ContextualIdentity -and (!$Background -or ($ContextualLoad -and $Samples -ne 62) -or (!$ContextualLoad -and $Samples -ne 1) -or $Smoke -or $SendFixture -or $Continuity -or $MigrationFixture -or $Drafts -or $ContactFlow -or $Unicode -or $Attachments -or $Groups -or $GroupFiles -or $Channels -or $Revisions)){throw 'Run the disposable contextual contact migration separately'}
if(($ContextualFresh -or $ContextualRooms -or $ContextualPairDiagnostic -or $ContextualDeviceAdvance -or $ContextualLoad -or $ContextualMixedV8) -and !$ContextualIdentity){throw 'Scoped fixtures require the contextual identity case'}
if($ContextualAdvanceExpiry -and (!$ContextualDeviceAdvance -or !$ContextualPairDiagnostic)){throw 'Expiry controls require the scoped device pair fixture'}
if($ContextualRecoveryCheckpoint -and (!$ContextualDeviceAdvance -or !$ContextualPairDiagnostic -or $ContextualAdvanceExpiry)){throw 'Run the recovery checkpoint with ordinary device advance in the scoped pair fixture'}
if($ContextualInterruptV8 -and (!$ContextualMixedV8 -or $ContextualSeedV8)){throw 'Run interruption fixtures only while migrating a disposable prior build profile'}
if($ContextualDisclosureOnly){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','ContextualIdentity','ContextualDisclosureOnly')})
    if(!$ContextualIdentity -or !$Background -or $Samples -ne 1 -or $other.Count){throw 'Run the disposable disclosure receipt case separately with -Background -Samples 1'}
}
if($DirectCloseStage -and !$DirectProgressClose){throw 'Select close stage with -DirectProgressClose'}
if($DirectProgressClose){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','DirectProgressClose','DirectCloseStage')})
    if(!$Background -or $Samples -ne 1 -or $other.Count){throw 'Run the disposable Direct progress and close fixture separately with -Background -Samples 1'}
}
if(($RepliesPreviousImage -or $RepliesCase) -and !$MessageReplies){throw 'Select the reply scenario with -MessageReplies'}
if($MessageReplies){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','MessageReplies','RepliesPreviousImage','RepliesCase')})
    if(!$Background -or $Samples -notin @(1,62) -or ($RepliesPreviousImage -and ($Samples -ne 1 -or $RepliesCase)) -or ($RepliesCase -and $Samples -ne 1) -or $other.Count){throw 'Run the disposable reply fixture separately with -Background and -Samples 1 or 62'}
}
if(($ReactionsPreviousImage -or $ReactionsCase) -and !$MessageReactions){throw 'Select the reaction migration with -MessageReactions'}
if($MessageReactions){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','MessageReactions','ReactionsPreviousImage','ReactionsCase')})
    if(!$Background -or $Samples -ne 1 -or ($ReactionsPreviousImage -and $ReactionsCase) -or $other.Count){throw 'Run the disposable message reactions separately with -Background -Samples 1'}
}
if(($ForwardingPreviousImage -or $ForwardingCleanupOnly) -and !$MessageForwarding){throw 'Select the forwarding case with -MessageForwarding'}
if($MessageForwarding){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','MessageForwarding','ForwardingPreviousImage','ForwardingCleanupOnly')})
    if(!$Background -or $Samples -ne 1 -or $other.Count -or ($ForwardingPreviousImage -and $ForwardingCleanupOnly)){throw 'Run the disposable forwarding case separately with -Background -Samples 1'}
}
$recoveryCases=@($AccountRecoveryRooms,$AccountRecoveryMemberRooms,$AccountRecoveryLegacyRooms,$AccountRecoveryEarlyTarget | Where-Object {$_}).Count
if($recoveryCases -and (!$AccountRecovery -or $Samples -ne 1 -or $recoveryCases -ne 1)){
    throw 'Select exactly one isolated recovery case with -AccountRecovery -Background -Samples 1'
}
if($RecoveryDhtReady -and !$AccountRecovery){throw 'A recovery topology is valid only for the disposable account recovery case'}
if($AccountRecovery){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','AccountRecovery','RecoveryDhtReady','AccountRecoveryRooms','AccountRecoveryMemberRooms','AccountRecoveryLegacyRooms','AccountRecoveryEarlyTarget')})
    if(!$Background -or $Samples -notin @(1,62) -or $other.Count -or !$RecoveryDhtReady){throw 'Run disposable account recovery separately with -Background, -Samples 1 or 62, and a ready isolated topology'}
    $RecoveryDhtReady=(Resolve-Path -LiteralPath $RecoveryDhtReady).Path
    $recoveryTopologyRoot=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../.tmp/usable-peer-chat'))+[IO.Path]::DirectorySeparatorChar
    if(!$RecoveryDhtReady.StartsWith($recoveryTopologyRoot,[StringComparison]::OrdinalIgnoreCase) -or
        (Split-Path -Leaf $RecoveryDhtReady) -cne 'dht-ready.json' -or
        !(Split-Path -Leaf (Split-Path -Parent $RecoveryDhtReady)).StartsWith('recovery-gui-dht-') -or
        (Get-Item -LiteralPath $RecoveryDhtReady).Length -gt 4096){throw 'Expected the disposable recovery topology receipt'}
}
if(($NotificationsPrevious -or $NotificationsWorkspace -or $NotificationsAdapter) -and !$Notifications){throw 'Select the notifications case with -Notifications'}
if($Notifications){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','Notifications','NotificationsPrevious','NotificationsWorkspace','NotificationsAdapter')})
    if(!$Background -or $Samples -notin @(1,62) -or $other.Count -or (@($NotificationsPrevious,$NotificationsWorkspace,$NotificationsAdapter | Where-Object {$_}).Count -gt 1) -or (($NotificationsPrevious -or $NotificationsWorkspace -or $NotificationsAdapter) -and $Samples -ne 1)){throw 'Run disposable notifications separately with -Background and -Samples 1 or 62'}
}
if($ConversationFilesLegacy -and (!$ConversationFiles -or $Samples -ne 1)){throw 'Use the focused conversation-files Legacy scenario'}
if($ConversationFilesHistorical -and (!$ConversationFiles -or $Samples -ne 1 -or $ConversationFilesLegacy)){throw 'Use the focused conversation-files historical scenario'}
if($ConversationFilesVisibility -and (!$ConversationFiles -or $Samples -ne 1 -or $ConversationFilesLegacy -or $ConversationFilesHistorical)){throw 'Use the focused conversation-files visibility scenario'}
if($ConversationFiles){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','ConversationFiles','ConversationFilesLegacy','ConversationFilesHistorical','ConversationFilesVisibility')})
    if(!$Background -or $Samples -notin @(1,62) -or $other.Count){throw 'Run disposable conversation files with -Background and -Samples 1 or 62'}
}
if($ImageViewingPrevious -and !$ImageViewing){throw 'Select the mixed image viewing case with -ImageViewing'}
if($ImageViewing){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','ImageViewing','ImageViewingPrevious')})
    if(!$Background -or $Samples -notin @(1,62) -or ($ImageViewingPrevious -and $Samples -ne 1) -or $other.Count){throw 'Run disposable image viewing with -Background and -Samples 1 or 62'}
}
if($LocalSearchReview -and (!$LocalSearch -or $Samples -ne 1)){throw 'Select review with -LocalSearch -Background -Samples 1'}
if($LocalSearch){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','LocalSearch','LocalSearchReview')})
    if(!$Background -or $Samples -notin @(1,62) -or $other.Count){throw 'Run the disposable local search separately with -Background and -Samples 1 or 62'}
}
if($UnreadNavigation){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','UnreadNavigation','ReadingPreviousImage','ReadingOverflowCase')})
    if(!$Background -or $Samples -ne 1 -or $other.Count){throw 'Run the disposable unread navigation separately with -Background -Samples 1'}
}
if(($ReadingPreviousImage -or $ReadingOverflowCase) -and !$UnreadNavigation -or ($ReadingPreviousImage -and $ReadingOverflowCase)){throw 'Choose one isolated unread navigation fixture'}
if($ConversationWorkspace){
    $other=@($PSBoundParameters.Keys | Where-Object {$_ -notin @('Exe','Evidence','Samples','Background','ConversationWorkspace')})
    if(!$Background -or $Samples -ne 1 -or $other.Count){throw 'Run the disposable conversation workspace separately with -Background -Samples 1'}
}
if($ContextualPrivacy -and (!$ContextualIdentity -or !$ContextualFresh)){throw 'Privacy fixture requires newly scoped contacts'}
if($ContextualLegacyContinuity -and (!$ContextualIdentity -or $ContextualMixedV8 -or $ContextualRooms)){throw 'Legacy and scoped room pairs each fill the two active room slots; run them separately'}
if($ContextualRenewal -and (!$ContextualIdentity -or $ContextualFresh -or $ContextualRooms -or $ContextualDeviceAdvance -or $ContextualLoad -or $ContextualMixedV8 -or $ContextualLegacyContinuity)){throw 'Scope renewal is a separate disposable fixture'}
if($ContextualDecline -and (!$ContextualIdentity -or !$ContextualPairDiagnostic -or $ContextualFresh -or $ContextualRooms -or $ContextualDeviceAdvance -or $ContextualLoad -or $ContextualMixedV8 -or $ContextualLegacyContinuity -or $ContextualRenewal)){throw 'Run the disposable two-profile refusal fixture separately'}
if($ContextualLoad -and (!$ContextualFresh -or !$ContextualRooms -or $ContextualPairDiagnostic)){throw 'Scoped load requires the full contacts and mixed rooms case'}
if($ContextualMixedV8 -and ($ContextualFresh -or $ContextualRooms -or $ContextualPairDiagnostic -or $ContextualDeviceAdvance -or $ContextualLoad)){throw 'Run the v8 profile bridge separately'}
if($ContextualLegacyPeerV8 -and (!$ContextualMixedV8 -or $ContextualSeedV8 -or $ContextualResumeV8 -or $ContextualInterruptV8)){throw 'Run the Legacy peer fixture separately from migration'}
if(($ContextualSeedV8 -or $ContextualResumeV8) -and (!$ContextualMixedV8 -or ($ContextualSeedV8 -and $ContextualResumeV8))){throw 'Use one v8 seed or resume lane'}
if($ContextualResumeV8){
    $ContextualResumeV8=[IO.Path]::GetFullPath($ContextualResumeV8)
    if((Split-Path $ContextualResumeV8 -Parent) -ine [IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat')) -or !(Split-Path $ContextualResumeV8 -Leaf).StartsWith('gui-public-')){throw 'Own disposable predecessor seed required'}
    $seedRun=Get-Content -LiteralPath (Join-Path $ContextualResumeV8 'outer.json') -Raw | ConvertFrom-Json
    if(!$seedRun.passed -or $seedRun.forced -or !$seedRun.empty_owned_job){throw 'Ordinary predecessor seed closure required'}
}
if(($AttachmentLegacySeed -or $AttachmentLegacyEvidence) -and (!$Attachments -or ($AttachmentLegacySeed -and ($AttachmentLegacyEvidence -or $AttachmentPreviousExe -or $Samples -ne 1)))){throw 'The attachment predecessor seed is a separate disposable text-only run'}
if($AttachmentLegacyEvidence){$AttachmentLegacyEvidence=[IO.Path]::GetFullPath($AttachmentLegacyEvidence)}
if($AttachmentPreviousExe){
    $AttachmentPreviousExe=[IO.Path]::GetFullPath($AttachmentPreviousExe)
    $fixtureRoot=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'
    if(!$Attachments -or !$AttachmentPreviousExe.StartsWith($fixtureRoot,[StringComparison]::OrdinalIgnoreCase) -or (Split-Path $AttachmentPreviousExe -Leaf) -ine 'kilogram-windows.exe'){throw 'Only a disposable predecessor image may be used for attachment profile refusal'}
}
if(!(Split-Path $Evidence -Parent).Equals([IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat')),[StringComparison]::OrdinalIgnoreCase) -or (Test-Path -LiteralPath $Evidence) -or !(Split-Path $Evidence -Leaf).StartsWith('gui-public-')){throw 'Fresh direct disposable GUI evidence required'}
if($Exe -ine [IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe'))){throw 'Use the chosen stable GUI executable path'}
[void][IO.Directory]::CreateDirectory($Evidence)
$pins=[ordered]@{};foreach($p in @($PSCommandPath,(Join-Path $PSScriptRoot 'test-peer-chat-desktop.py'),(Join-Path $PSScriptRoot 'peer_chat_gui_background.py'),(Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1'),$Exe,(Join-Path (Split-Path $Exe) 'kilogram-cli.exe'),(Join-Path (Split-Path $Exe) 'kilogram-peer.exe'),(Join-Path (Split-Path $Exe) 'kilogram-bootstrap.exe'))){$pins[$p]=(Get-FileHash -LiteralPath $p).Hash.ToLowerInvariant()}
$pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
if($FileRecovery -or $ConversationWorkspace -or $UnreadNavigation -or $LocalSearch -or $DirectProgressClose -or $MessageReplies -or $MessageReactions -or $MessageForwarding -or $ImageViewing -or $ConversationFiles -or $Notifications -or $AccountRecovery){
    $recoveryDriver=Join-Path $PSScriptRoot 'test-peer-chat-file-recovery.py'
    $names=@('test-peer-chat-file-recovery.py','test-peer-chat-contextual-identity.py','test-peer-chat-groups.py','test-peer-chat-group-files.py','test-peer-chat-attachments.py','test-peer-chat-revisions.py','test-peer-chat-channels.py')
    if($MessageReplies){
        $repliesDriver=Join-Path $PSScriptRoot 'test-peer-chat-message-replies.py'
        $names+=@('test-peer-chat-message-replies.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($RepliesPreviousImage){
            $priorBuild=Get-Content -LiteralPath (Join-Path $repo '.tmp/usable-peer-chat/direct-progress-close-build-02/build-receipt.json') -Raw | ConvertFrom-Json
            $priorDir=Join-Path $repo '.tmp/usable-peer-chat/message-replies-prior-product-images-01/target'
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $priorDir $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $priorBuild.images.$name){throw 'Reply predecessor image drift'}
            }
            $repliesOld=Join-Path $priorDir 'kilogram-windows.exe'
        }
    }
    if($MessageReactions){
        $reactionsDriver=Join-Path $PSScriptRoot 'test-peer-chat-message-reactions.py'
        $names+=@('test-peer-chat-message-reactions.py','test-peer-chat-message-replies.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($ReactionsPreviousImage){
            $previous=Join-Path $repo '.tmp/usable-peer-chat/message-reactions-implementation-01/prior-product-01'
            $priorArchive=Get-Content -LiteralPath (Join-Path $previous 'archive.json') -Raw | ConvertFrom-Json
            $priorTarget=Join-Path $previous 'verification-scale'
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $priorTarget $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $priorArchive.'target/verification-scale'.$name){throw 'Reaction predecessor image drift'}
            }
            $reactionsOld=Join-Path $priorTarget 'kilogram-windows.exe'
        }
    }
    if($AccountRecovery){
        $accountRecoveryDriver=Join-Path $PSScriptRoot 'test-peer-chat-account-recovery.py'
        $names+='test-peer-chat-account-recovery.py'
        if($AccountRecoveryMemberRooms){$names+='test-peer-chat-account-recovery-member-rooms.py'}
        if($AccountRecoveryLegacyRooms){$names+='test-peer-chat-account-recovery-legacy-rooms.py'}
        if($Samples -eq 62){$names+=@('test-peer-chat-account-recovery-load.py','test-peer-chat-unread-navigation.py')}
        $pins[$RecoveryDhtReady]=(Get-FileHash -LiteralPath $RecoveryDhtReady).Hash.ToLowerInvariant()
    }
    if($Notifications){
        $notificationDriver=Join-Path $PSScriptRoot 'test-peer-chat-notifications.py'
        $names+=@('test-peer-chat-notifications.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($NotificationsWorkspace){$names+=@('test-peer-chat-message-replies.py','test-peer-chat-message-forwarding.py','test-peer-chat-image-viewing.py')}
        if($NotificationsPrevious){
            $prior=Join-Path $repo '.tmp/usable-peer-chat/notifications-implementation-01/volume-c/prior-product/stable-gui'
            $reference=Get-Content -LiteralPath (Join-Path $repo '.tmp/usable-peer-chat/group-reinvitation-progress-01/product-build-02/build-receipt.json') -Raw | ConvertFrom-Json
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $prior $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $reference.images.$name){throw 'Notification predecessor image drift'}
            }
            $notificationPrevious=Join-Path $prior 'kilogram-windows.exe'
        }
    }
    if($ConversationFiles){
        $conversationFilesDriver=Join-Path $PSScriptRoot 'test-peer-chat-conversation-files.py'
        $names+=@('test-peer-chat-conversation-files.py','test-peer-chat-image-viewing.py','test-peer-chat-message-forwarding.py','test-peer-chat-message-replies.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
    }
    if($ImageViewing){
        $imageDriver=Join-Path $PSScriptRoot 'test-peer-chat-image-viewing.py'
        $names+=@('test-peer-chat-image-viewing.py','test-peer-chat-message-forwarding.py','test-peer-chat-message-replies.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($ImageViewingPrevious){
            $prior=Join-Path $repo '.tmp/usable-peer-chat/image-viewing-implementation-01/previous-product-images-02/target/verification-scale'
            $priorBuild=Get-Content -LiteralPath (Join-Path $repo '.tmp/usable-peer-chat/message-forwarding-implementation-01/product-build-cached-05/build-receipt.json') -Raw | ConvertFrom-Json
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $prior $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $priorBuild.images.$name){throw 'Image-viewing predecessor image drift'}
            }
            $imageOld=Join-Path $prior 'kilogram-windows.exe'
        }
    }
    if($MessageForwarding){
        $forwardDriver=Join-Path $PSScriptRoot 'test-peer-chat-message-forwarding.py'
        $names+=@('test-peer-chat-message-forwarding.py','test-peer-chat-message-replies.py','test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($ForwardingPreviousImage){
            $prior=Join-Path $repo '.tmp/usable-peer-chat/message-forwarding-implementation-01/prior-product-01'
            $previous=Get-Content -LiteralPath (Join-Path $prior 'archive.json') -Raw | ConvertFrom-Json
            $forwardOld=Join-Path $prior 'kilogram-windows.exe'
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $prior $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $previous.images.$name){throw 'Forwarding predecessor image drift'}
            }
        }
    }
    if($DirectProgressClose){
        $progressDriver=Join-Path $PSScriptRoot 'test-peer-chat-direct-progress-close.py'
        $names+='test-peer-chat-direct-progress-close.py'
    }
    if($LocalSearch){
        $searchDriver=Join-Path $PSScriptRoot 'test-peer-chat-local-search.py'
        $names+=@('test-peer-chat-local-search.py','test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
    }
    if($ConversationWorkspace){
        $workspaceDriver=Join-Path $PSScriptRoot 'test-peer-chat-conversation-workspace.py'
        $names+='test-peer-chat-conversation-workspace.py'
    }
    if($UnreadNavigation){
        $readingDriver=Join-Path $PSScriptRoot 'test-peer-chat-unread-navigation.py'
        $names+=@('test-peer-chat-unread-navigation.py','test-peer-chat-conversation-workspace.py')
        if($ReadingPreviousImage){
            $readingOld=Join-Path $repo '.tmp/usable-peer-chat/unread-navigation-prior-product-images-01/kilogram-windows.exe'
            $archive=Split-Path $readingOld -Parent
            $prior=Get-Content -LiteralPath (Join-Path $archive 'sha256.json') -Raw | ConvertFrom-Json
            foreach($name in 'kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe'){
                $path=Join-Path $archive $name
                $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
                if($pins[$path] -cne $prior.$name){throw 'Reading predecessor image drift'}
            }
        }
    }
    foreach($name in $names){
        $driverPath=Join-Path $PSScriptRoot $name
        $pins[$driverPath]=(Get-FileHash -LiteralPath $driverPath).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $driverPath -Destination $Evidence
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($OlmCompatibility){
    $olmDriver=Join-Path $PSScriptRoot 'test-peer-chat-olm-compatibility.py'
    $olmPrevious=Join-Path $repo '.tmp/usable-peer-chat/gui-bin-olm-compat/kilogram-windows.exe'
    $olmObserver=Join-Path $repo 'target/verification-scale/examples/olm_compat_observer.exe'
    $olmScopeDriver=Join-Path $PSScriptRoot 'test-peer-chat-contextual-identity.py'
    foreach($path in @($olmDriver,$olmScopeDriver,$olmObserver,$olmPrevious,(Join-Path (Split-Path $olmPrevious) 'kilogram-cli.exe'),(Join-Path (Split-Path $olmPrevious) 'kilogram-peer.exe'),(Join-Path (Split-Path $olmPrevious) 'kilogram-bootstrap.exe'))){
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
    Copy-Item -LiteralPath $olmDriver,$olmScopeDriver -Destination $Evidence
}
if($ContextualIdentity){
    $scopeDriver=Join-Path $PSScriptRoot 'test-peer-chat-contextual-identity.py'
    $pins[$scopeDriver]=(Get-FileHash -LiteralPath $scopeDriver).Hash.ToLowerInvariant()
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
    Copy-Item -LiteralPath $scopeDriver -Destination $Evidence
    foreach($path in @('test-peer-chat-groups.py','test-peer-chat-group-files.py','test-peer-chat-attachments.py','test-peer-chat-channels.py','test-peer-chat-revisions.py')){
        $driverPath=Join-Path $PSScriptRoot $path
        $pins[$driverPath]=(Get-FileHash -LiteralPath $driverPath).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $driverPath -Destination $Evidence
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($ContextualResumeV8){
    foreach($part in @('outer.json','inputs.json','gui-public-case/v8-seed.json')){
        $fixture=Join-Path $ContextualResumeV8 $part
        $pins[$fixture]=(Get-FileHash -LiteralPath $fixture).Hash.ToLowerInvariant()
    }
}
if($ContextualMixedV8){
    $v8=Join-Path $repo '.tmp/usable-peer-chat/gui-bin-v8-compat'
    foreach($name in @('kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe')){
        $path=Join-Path $v8 $name
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($Channels){
    $channelDriver=Join-Path $PSScriptRoot 'test-peer-chat-channels.py'
    foreach($path in @($channelDriver,(Join-Path $PSScriptRoot 'test-peer-chat-group-files.py'),(Join-Path $PSScriptRoot 'test-peer-chat-groups.py'),(Join-Path $PSScriptRoot 'test-peer-chat-attachments.py'))){
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $path -Destination $Evidence
    }
    if($ChannelMixedV6){
        $v6=Join-Path $repo '.tmp/usable-peer-chat/gui-bin-v6-compat'
        foreach($name in @('kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe')){
            $path=Join-Path $v6 $name
            $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($Revisions){
    $revisionDriver=Join-Path $PSScriptRoot 'test-peer-chat-revisions.py'
    foreach($path in @($revisionDriver,(Join-Path $PSScriptRoot 'test-peer-chat-channels.py'),(Join-Path $PSScriptRoot 'test-peer-chat-group-files.py'),(Join-Path $PSScriptRoot 'test-peer-chat-groups.py'),(Join-Path $PSScriptRoot 'test-peer-chat-attachments.py'))){
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $path -Destination $Evidence
    }
    if($RevisionMixedV7){
        $revisionV7=Join-Path $repo '.tmp/usable-peer-chat/gui-bin-v7-compat'
        foreach($name in @('kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe')){
            $path=Join-Path $revisionV7 $name
            $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($Drafts){$draftDriver=Join-Path $PSScriptRoot 'test-peer-chat-drafts.py';$pins[$draftDriver]=(Get-FileHash -LiteralPath $draftDriver).Hash.ToLowerInvariant();$pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8;Copy-Item -LiteralPath $draftDriver -Destination (Join-Path $Evidence 'draft-driver.py')}
if($ContactFlow){$contactDriver=Join-Path $PSScriptRoot 'test-peer-chat-contact-flow.py';$pins[$contactDriver]=(Get-FileHash -LiteralPath $contactDriver).Hash.ToLowerInvariant();$draftIoFixture=Join-Path $PSScriptRoot 'test-peer-chat-drafts.py';$pins[$draftIoFixture]=(Get-FileHash -LiteralPath $draftIoFixture).Hash.ToLowerInvariant();$pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8;Copy-Item -LiteralPath $contactDriver -Destination (Join-Path $Evidence 'contact-flow-driver.py');Copy-Item -LiteralPath $draftIoFixture -Destination (Join-Path $Evidence 'draft-io-fixture.py')}
if($Unicode){$unicodeDriver=Join-Path $PSScriptRoot 'test-peer-chat-unicode.py';$pins[$unicodeDriver]=(Get-FileHash -LiteralPath $unicodeDriver).Hash.ToLowerInvariant();$pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8;Copy-Item -LiteralPath $unicodeDriver -Destination (Join-Path $Evidence 'unicode-driver.py')}
if($Groups){
    $groupDriver=Join-Path $PSScriptRoot 'test-peer-chat-groups.py'
    foreach($path in @($groupDriver,(Join-Path $PSScriptRoot 'test-peer-chat-attachments.py'))){
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $path -Destination $Evidence
    }
    if($GroupLegacyEvidence){
        $GroupLegacyEvidence=[IO.Path]::GetFullPath($GroupLegacyEvidence)
        if((Split-Path $GroupLegacyEvidence -Parent) -ine (Join-Path $repo '.tmp/usable-peer-chat') -or
            (Split-Path $GroupLegacyEvidence -Leaf) -notlike 'gui-public-groups-legacy-*'){throw 'Only a disposable v4 seed can be reopened'}
        foreach($file in @('outer.json','inputs.json','before-upgrade.json','gui-public-case/groups-result.json')){
            $path=Join-Path $GroupLegacyEvidence $file;$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
        if($GroupResumePending){
            $path=Join-Path $GroupLegacyEvidence 'before-resume.json'
            $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($GroupFiles){
    $groupFileDriver=Join-Path $PSScriptRoot 'test-peer-chat-group-files.py'
    foreach($path in @($groupFileDriver,(Join-Path $PSScriptRoot 'test-peer-chat-groups.py'),(Join-Path $PSScriptRoot 'test-peer-chat-attachments.py'))){
        $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        Copy-Item -LiteralPath $path -Destination $Evidence
    }
    if($GroupFileMixedV5){
        $mixedV5Directory=Join-Path $repo '.tmp/usable-peer-chat/gui-bin-v5-compat'
        $mixedV5=Join-Path $mixedV5Directory 'kilogram-windows.exe'
        foreach($name in @('kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe')){
            $path=Join-Path $mixedV5Directory $name
            $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    if($GroupFileV5Evidence){
        $GroupFileV5Evidence=[IO.Path]::GetFullPath($GroupFileV5Evidence)
        if((Split-Path $GroupFileV5Evidence -Parent) -ine (Join-Path $repo '.tmp/usable-peer-chat') -or
            (Split-Path $GroupFileV5Evidence -Leaf) -notlike 'gui-public-group-files-v5-*'){throw 'Only a disposable group-file v5 seed can be reopened'}
        foreach($file in @('outer.json','inputs.json','gui-public-case/group-files-result.json')){
            $path=Join-Path $GroupFileV5Evidence $file;$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    if($GroupFileV6Refusal){
        $GroupFileV6Refusal=[IO.Path]::GetFullPath($GroupFileV6Refusal)
        if((Split-Path $GroupFileV6Refusal -Parent) -ine (Join-Path $repo '.tmp/usable-peer-chat') -or
            (Split-Path $GroupFileV6Refusal -Leaf) -notlike 'gui-public-group-files-v6-*'){throw 'Only a disposable converted v6 result can be checked'}
        foreach($file in @('outer.json','inputs.json','gui-public-case/group-files-result.json')){
            $path=Join-Path $GroupFileV6Refusal $file;$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
}
if($Attachments){
    $attachmentDriver=Join-Path $PSScriptRoot 'test-peer-chat-attachments.py'
    $pins[$attachmentDriver]=(Get-FileHash -LiteralPath $attachmentDriver).Hash.ToLowerInvariant()
    if($AttachmentPreviousExe){
        foreach($name in @('kilogram-windows.exe','kilogram-cli.exe','kilogram-peer.exe','kilogram-bootstrap.exe')){
            $path=Join-Path (Split-Path $AttachmentPreviousExe) $name
            $pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    if($AttachmentLegacyEvidence){
        $allowed=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))
        if((Split-Path $AttachmentLegacyEvidence -Parent) -ine $allowed -or (Split-Path $AttachmentLegacyEvidence -Leaf) -notlike 'gui-public-attachments-legacy-*'){throw 'Only a disposable predecessor case may be reopened'}
        foreach($file in @('outer.json','inputs.json','before-upgrade.json','gui-public-case/attachments-result.json')){
            $path=Join-Path $AttachmentLegacyEvidence $file;$pins[$path]=(Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()
        }
    }
    $pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8
    Copy-Item -LiteralPath $attachmentDriver -Destination (Join-Path $Evidence 'attachment-driver.py')
}
if($DraftDormantFixture){$DraftDormantFixture=[IO.Path]::GetFullPath($DraftDormantFixture);$prefix=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\';if(!$DraftDormantFixture.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase)){throw 'Own native fixture only'};$pins[$DraftDormantFixture]=(Get-FileHash -LiteralPath $DraftDormantFixture).Hash.ToLowerInvariant();$nativeOuter=Join-Path (Split-Path (Split-Path $DraftDormantFixture)) 'outer.json';$pins[$nativeOuter]=(Get-FileHash -LiteralPath $nativeOuter).Hash.ToLowerInvariant();$pins|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'inputs.json') -Encoding UTF8}
Copy-Item -LiteralPath $PSCommandPath -Destination (Join-Path $Evidence 'runner.ps1');Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'test-peer-chat-desktop.py') -Destination (Join-Path $Evidence 'driver.py')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'peer_chat_gui_background.py') -Destination (Join-Path $Evidence 'background-observer.py')
$work=if($Smoke -or $SendFixture -or $ContextualDisclosureOnly){300}else{1500};$whole=$work+60;$active=$work-60
if($GroupFiles){
    @{profile_seed_v5=[bool]$GroupFileSeedV5;v5_seed=$GroupFileV5Evidence;v6_refusal=$GroupFileV6Refusal;mixed_v5=[bool]$GroupFileMixedV5;membership=[bool]$GroupFileMembership;minimum_qualifying_samples=62;max_ms=2000;p95_ms=500}|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $Evidence 'group-files-invocation.json') -Encoding UTF8
}
@{samples=$(if($ContactFlow -or $Unicode){0}else{$Samples});send_fixture=[bool]$SendFixture;smoke=[bool]$Smoke;continuity=[bool]$Continuity;drafts=[bool]$Drafts;contact_flow=[bool]$ContactFlow;unicode=[bool]$Unicode;attachments=[bool]$Attachments;groups=[bool]$Groups;background=[bool]$Background;olm_compatibility=[bool]$OlmCompatibility;file_recovery=[bool]$FileRecovery;conversation_workspace=[bool]$ConversationWorkspace;unread_navigation=[bool]$UnreadNavigation;message_replies=[bool]$MessageReplies;message_reactions=[bool]$MessageReactions;message_forwarding=[bool]$MessageForwarding;notifications=[bool]$Notifications;account_recovery=[bool]$AccountRecovery;account_recovery_rooms=[bool]$AccountRecoveryRooms;account_recovery_member_rooms=[bool]$AccountRecoveryMemberRooms;account_recovery_legacy_rooms=[bool]$AccountRecoveryLegacyRooms;account_recovery_early_target=[bool]$AccountRecoveryEarlyTarget;notification_previous=[bool]$NotificationsPrevious;notification_workspace=[bool]$NotificationsWorkspace;notification_adapter=[bool]$NotificationsAdapter;conversation_files=[bool]$ConversationFiles;conversation_files_legacy=[bool]$ConversationFilesLegacy;conversation_files_historical=[bool]$ConversationFilesHistorical;conversation_files_visibility=[bool]$ConversationFilesVisibility;image_viewing=[bool]$ImageViewing;image_viewing_previous=[bool]$ImageViewingPrevious;forwarding_previous_image=[bool]$ForwardingPreviousImage;forwarding_cleanup_only=[bool]$ForwardingCleanupOnly;reactions_previous_image=[bool]$ReactionsPreviousImage;replies_previous_image=[bool]$RepliesPreviousImage;local_search=[bool]$LocalSearch;local_search_review=[bool]$LocalSearchReview;direct_progress_close=[bool]$DirectProgressClose;direct_close_stage=[bool]$DirectCloseStage;reading_previous_image=[bool]$ReadingPreviousImage;reading_overflow_case=[bool]$ReadingOverflowCase;contextual_identity=[bool]$ContextualIdentity;contextual_device=[bool]$ContextualDeviceAdvance;contextual_advance_expiry=$ContextualAdvanceExpiry;contextual_recovery_checkpoint=[bool]$ContextualRecoveryCheckpoint;contextual_decline=[bool]$ContextualDecline;contextual_rooms=[bool]$ContextualRooms;contextual_fresh=[bool]$ContextualFresh;contextual_pair_diagnostic=[bool]$ContextualPairDiagnostic;contextual_load=[bool]$ContextualLoad;contextual_mixed_v8=[bool]$ContextualMixedV8;contextual_legacy_peer_v8=[bool]$ContextualLegacyPeerV8;contextual_seed_v8=[bool]$ContextualSeedV8;contextual_resume_v8=[bool]$ContextualResumeV8;contextual_interrupt_v8=[bool]$ContextualInterruptV8;contextual_privacy=[bool]$ContextualPrivacy;contextual_disclosure_only=[bool]$ContextualDisclosureOnly;contextual_legacy_continuity=[bool]$ContextualLegacyContinuity;contextual_renewal=[bool]$ContextualRenewal;active_seconds=$active;work_seconds=$work;whole_seconds=$whole;physical_network=$false;latency=$(if($Background){'offscreen pointer-down controller clock to actual receiver GPU widget readback; not visible/DWM/native input'}else{'one causal pointer-down controller clock to actual receiver GPU widget readback; no native keyboard-focus claim'});p95_ms=500;minimum_qualifying_samples=62;p95_gate_applied=($Samples -ge 62 -and !$SendFixture -and !$Drafts -and !$ContactFlow -and !$Unicode);max_ms=2000}|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $Evidence 'invocation.json') -Encoding UTF8
. (Join-Path $PSScriptRoot 'migration-s5-l1-deadline.ps1');$guard=[KilogramS5Deadline]::new($work,$whole,[KilogramS5Deadline]::TickNow());$p=$null;$exit=$null;$primary=$null;$oeof=$false;$eeof=$false;$same=$false
try {
 $si=[Diagnostics.ProcessStartInfo]::new();$si.FileName='C:/Users/Paul/.cache/codex-runtimes/codex-primary-runtime/dependencies/python/python.exe'
 $si.Arguments='-X utf8 -B "'+(Join-Path $PSScriptRoot 'test-peer-chat-desktop.py')+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples+$(if($Smoke){' --smoke'}else{''})
 if($Drafts){$si.Arguments='-X utf8 -B "'+$draftDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active}
 if($ContactFlow){$si.Arguments='-X utf8 -B "'+$contactDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active}
 if($Unicode){$si.Arguments='-X utf8 -B "'+$unicodeDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active}
 if($Attachments){$si.Arguments='-X utf8 -B "'+$attachmentDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples}
 if($Groups){$si.Arguments='-X utf8 -B "'+$groupDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples}
 if($GroupFiles){$si.Arguments='-X utf8 -B "'+$groupFileDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples}
 if($Channels){$si.Arguments='-X utf8 -B "'+$channelDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples}
 if($OlmCompatibility){$si.Arguments='-X utf8 -B "'+$olmDriver+'" --exe "'+$Exe+'" --old "'+$olmPrevious+'" --observer "'+$olmObserver+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active}
 if($FileRecovery){$si.Arguments='-X utf8 -B "'+$recoveryDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($Samples -eq 62){' --load'}else{''})}
 if($UnreadNavigation){$si.Arguments='-X utf8 -B "'+$readingDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($ReadingPreviousImage){' --previous "'+$readingOld+'"'}elseif($ReadingOverflowCase){' --overflow'}else{''})}
 if($DirectProgressClose){$si.Arguments='-X utf8 -B "'+$progressDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($DirectCloseStage){' --close-stage'}else{''})}
 if($MessageReplies){$si.Arguments='-X utf8 -B "'+$repliesDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($RepliesPreviousImage){' --previous "'+$repliesOld+'"'}elseif($Samples -eq 62){' --load'}elseif($RepliesCase){' --only '+$RepliesCase}else{''})}
 if($MessageReactions){$si.Arguments='-X utf8 -B "'+$reactionsDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($ReactionsPreviousImage){' --previous "'+$reactionsOld+'"'}elseif($ReactionsCase){' --only '+$ReactionsCase})}
 if($AccountRecovery){$si.Arguments='-X utf8 -B "'+$accountRecoveryDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --isolated-dht "'+$RecoveryDhtReady+'"'+$(if($Samples -eq 62){' --load'}elseif($AccountRecoveryRooms){' --rooms'}elseif($AccountRecoveryMemberRooms){' --member-rooms'}elseif($AccountRecoveryLegacyRooms){' --legacy-rooms'}elseif($AccountRecoveryEarlyTarget){' --early-target'}else{''})}
 if($Notifications){$si.Arguments='-X utf8 -B "'+$notificationDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($Samples -eq 62){' --load'}elseif($NotificationsPrevious){' --previous "'+$notificationPrevious+'"'}elseif($NotificationsWorkspace){' --workspace'}elseif($NotificationsAdapter){' --adapter'}else{''})}
 if($ConversationFiles){$si.Arguments='-X utf8 -B "'+$conversationFilesDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($Samples -eq 62){' --load'}elseif($ConversationFilesLegacy){' --legacy-only'}elseif($ConversationFilesHistorical){' --historical-only'}elseif($ConversationFilesVisibility){' --visibility-only'}else{''})}
 elseif($ImageViewing){$si.Arguments='-X utf8 -B "'+$imageDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($Samples -eq 62){' --load'}elseif($ImageViewingPrevious){' --previous "'+$imageOld+'"'}else{''})}
 if($MessageForwarding){$si.Arguments='-X utf8 -B "'+$forwardDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($ForwardingPreviousImage){' --previous "'+$forwardOld+'"'}elseif($ForwardingCleanupOnly){' --cleanup'})}
 if($LocalSearch){$si.Arguments='-X utf8 -B "'+$searchDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($LocalSearchReview){' --review'}elseif($Samples -eq 62){' --load'}else{''})}
 if($ConversationWorkspace){$si.Arguments='-X utf8 -B "'+$workspaceDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active}
 if($ContextualIdentity){$si.Arguments='-X utf8 -B "'+$scopeDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+$(if($ContextualFresh){' --fresh'}else{''})+$(if($ContextualRooms){' --rooms'}else{''})+$(if($ContextualPairDiagnostic){' --pair-diagnostic'}else{''})+$(if($ContextualDeviceAdvance){' --device'}else{''})+$(if($ContextualAdvanceExpiry){' --advance-expiry '+$ContextualAdvanceExpiry}else{''})+$(if($ContextualRecoveryCheckpoint){' --recovery-checkpoint'}else{''})+$(if($ContextualLoad){' --load'}else{''})+$(if($ContextualMixedV8){' --mixed-v8 "'+(Join-Path $v8 'kilogram-windows.exe')+'"'}else{''})+$(if($ContextualSeedV8){' --seed-v8'}else{''})+$(if($ContextualResumeV8){' --resume-v8 "'+$ContextualResumeV8+'"'}else{''})+$(if($ContextualInterruptV8){' --interrupt-v8'}else{''})+$(if($ContextualPrivacy){' --privacy'}else{''})+$(if($ContextualLegacyContinuity){' --legacy-continuity'}else{''})+$(if($ContextualRenewal){' --renewal'}else{''})+$(if($ContextualLegacyPeerV8){' --legacy-peer-v8'}else{''})+$(if($ContextualDecline){' --decline'}else{''})}
 if($ContextualDisclosureOnly){$si.Arguments+=' --disclosure-only'}
 if($Revisions){$si.Arguments='-X utf8 -B "'+$revisionDriver+'" --exe "'+$Exe+'" --evidence "'+(Join-Path $Evidence 'gui-public-case')+'" --seconds '+$active+' --samples '+$Samples}
 if($RevisionMixedV7){$si.Arguments+=' --mixed-v7 "'+(Join-Path $revisionV7 'kilogram-windows.exe')+'"'}
 if($RevisionRollover){$si.Arguments+=' --rollover'}
 if($RevisionRoomsOnly){$si.Arguments+=' --rooms-only'}
 if($ChannelMixedV6){$si.Arguments+=' --mixed-v6 "'+(Join-Path $v6 'kilogram-windows.exe')+'"'}
 if($ChannelFileResume){$si.Arguments+=' --file-resume'}
 if($GroupFileSeedV5){$si.Arguments+=' --seed-v5'}
 if($GroupFileV5Evidence){$si.Arguments+=' --v5-evidence "'+$GroupFileV5Evidence+'"'}
 if($GroupFileV6Refusal){$si.Arguments+=' --v6-refusal "'+$GroupFileV6Refusal+'"'}
 if($GroupFileMixedV5){$si.Arguments+=' --mixed-v5 "'+$mixedV5+'"'}
 if($GroupFileMembership){$si.Arguments+=' --membership'}
 if($GroupLegacySeed){$si.Arguments+=' --legacy-seed'}
 if($GroupLegacyEvidence){$si.Arguments+=' --legacy-evidence "'+$GroupLegacyEvidence+'"'}
 if($GroupResumePending){$si.Arguments+=' --resume-pending'}
 if($GroupLegacyRefusal){$si.Arguments+=' --legacy-refusal'}
 if($AttachmentPreviousExe){$si.Arguments+=' --previous-exe "'+$AttachmentPreviousExe+'"'}
 if($AttachmentLegacySeed){$si.Arguments+=' --seed-legacy'}
 if($AttachmentLegacyEvidence){$si.Arguments+=' --legacy-evidence "'+$AttachmentLegacyEvidence+'"'}
 if($DraftDormantFixture){$si.Arguments+=' --dormant-fixture "'+$DraftDormantFixture+'"'}
 if($Background){$si.Arguments+=' --background'}
 if($Continuity){$si.Arguments+=' --continuity'}
 if($SendFixture){$si.Arguments+=' --send-fixture'}
 if($MigrationFixture){
  $MigrationFixture=[IO.Path]::GetFullPath($MigrationFixture)
  $fixtureRoot=[IO.Path]::GetFullPath((Join-Path $repo '.tmp/usable-peer-chat'))+'\'
  if(!$MigrationFixture.StartsWith($fixtureRoot,[StringComparison]::OrdinalIgnoreCase) -or $Smoke -or $Continuity){throw 'Explicit disposable migration fixture only'}
  $si.Arguments+=' --migration-fixture "'+$MigrationFixture+'"'
 }
 $si.UseShellExecute=$false;$si.CreateNoWindow=$true;$si.WorkingDirectory=$repo;$si.RedirectStandardOutput=$true;$si.RedirectStandardError=$true
 $p=[Diagnostics.Process]::Start($si);$guard.VerifyChild($p)
 $o=[IO.File]::Create((Join-Path $Evidence 'stdout.log'));$e=[IO.File]::Create((Join-Path $Evidence 'stderr.log'))
 try{$ot=$p.StandardOutput.BaseStream.CopyToAsync($o);$et=$p.StandardError.BaseStream.CopyToAsync($e);while(!$p.WaitForExit(200)){$guard.CheckWork()};$exit=$p.ExitCode;$oeof=$ot.Wait(2000);$eeof=$et.Wait(2000)}finally{$o.Dispose();$e.Dispose()}
 $same=$true;foreach($path in $pins.Keys){if((Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant() -cne $pins[$path]){$same=$false}}
}catch{$primary=$_.Exception.Message}finally{
 $first=@($guard.Children());$details=@(foreach($childId in $first){try{$proc=Get-Process -Id $childId -ErrorAction Stop;@{pid=$childId;name=$proc.ProcessName;path=$proc.Path;started=$proc.StartTime.ToUniversalTime().ToFileTimeUtc()}}catch{@{pid=$childId;error=$_.Exception.Message}}});@{ticks=[KilogramS5Deadline]::TickNow();pids=$first;details=$details}|ConvertTo-Json -Depth 5|Set-Content -LiteralPath (Join-Path $Evidence 'descendants-first.json') -Encoding UTF8
 $drain=[Diagnostics.Stopwatch]::StartNew();while(@($guard.Children()).Count -gt 0 -and $drain.ElapsedMilliseconds -lt 2000){Start-Sleep -Milliseconds 20}
 $last=@($guard.Children());$forced=$last.Count -gt 0;if($forced){$guard.CleanupChildren(6000)};$empty=@($guard.Children()).Count -eq 0;$guard.Finish();if($p){$p.Dispose()}
 @{passed=($exit -eq 0 -and !$primary -and !$forced -and $empty -and $same -and $oeof -and $eeof);exit=$exit;error=$primary;forced=$forced;empty_owned_job=$empty;inputs_unchanged=$same;stdout_eof=$oeof;stderr_eof=$eeof;first=$first;last=$last;work_seconds=$work;whole_seconds=$whole}|ConvertTo-Json -Depth 4|Set-Content -LiteralPath (Join-Path $Evidence 'outer.json') -Encoding UTF8
}
if($exit -ne 0 -or $primary -or $forced -or !$empty -or !$same -or !$oeof -or !$eeof){throw 'Public GUI qualification failed; preserve evidence'}
