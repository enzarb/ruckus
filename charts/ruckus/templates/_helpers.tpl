{{/*
Expand the name of the chart.
*/}}
{{- define "ruckus.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Create a default fully qualified app name.
*/}}
{{- define "ruckus.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "ruckus.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Common labels.
*/}}
{{- define "ruckus.labels" -}}
helm.sh/chart: {{ include "ruckus.chart" . }}
{{ include "ruckus.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{/*
Selector labels.
*/}}
{{- define "ruckus.selectorLabels" -}}
app.kubernetes.io/name: {{ include "ruckus.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/*
Component names.
*/}}
{{- define "ruckus.server.fullname" -}}
{{- printf "%s-server" (include "ruckus.fullname" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ruckus.web.fullname" -}}
{{- printf "%s-web" (include "ruckus.fullname" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
ServiceAccount name.
*/}}
{{- define "ruckus.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "ruckus.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/*
Public base URL derived from host unless overridden.
*/}}
{{- define "ruckus.publicBaseUrl" -}}
{{- if .Values.publicBaseUrl -}}
{{- .Values.publicBaseUrl | trimSuffix "/" -}}
{{- else -}}
{{- printf "https://%s" .Values.host -}}
{{- end -}}
{{- end -}}

{{/*
PGOP Cluster, Role, Database, and generated connection Secret names.
*/}}
{{- define "ruckus.pg.clusterName" -}}
{{- default (printf "%s-pg" (include "ruckus.fullname" .)) .Values.postgres.clusterName | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ruckus.pg.roleName" -}}
{{- default (printf "%s-app" (include "ruckus.fullname" .)) .Values.postgres.roleName | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ruckus.pg.databaseName" -}}
{{- default (include "ruckus.fullname" .) .Values.postgres.databaseName | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ruckus.pg.secretName" -}}
{{- if .Values.postgres.existingSecret -}}
{{- .Values.postgres.existingSecret -}}
{{- else -}}
{{- printf "%s-%s-credentials" (include "ruckus.pg.databaseName" .) (include "ruckus.pg.roleName" .) -}}
{{- end -}}
{{- end -}}

{{/*
Enzarb OidcClient CR name and generated Secret name ("enzarb-oidc-<name>").
*/}}
{{- define "ruckus.oidc.resourceName" -}}
{{- default (include "ruckus.fullname" .) .Values.oidc.client.name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "ruckus.oidc.secretName" -}}
{{- if .Values.oidc.existingSecret -}}
{{- .Values.oidc.existingSecret -}}
{{- else -}}
{{- printf "enzarb-oidc-%s" (include "ruckus.oidc.resourceName" .) -}}
{{- end -}}
{{- end -}}
