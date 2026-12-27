"""Logs and metrics to Application Insights, sent with the component's instrumentation key."""

import logging
import os

from azure.monitor.opentelemetry.exporter import AzureMonitorLogExporter, AzureMonitorMetricExporter
from opentelemetry.sdk._logs import LoggerProvider, LoggingHandler
from opentelemetry.sdk._logs.export import SimpleLogRecordProcessor
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import PeriodicExportingMetricReader


def setup(name):
    """Returns a logger and a function that counts one occurrence of a metric."""
    options = {"connection_string": os.environ["TELEMETRY_CONNECTION"]}
    logs = LoggerProvider()
    logs.add_log_record_processor(SimpleLogRecordProcessor(AzureMonitorLogExporter(**options)))
    log = logging.getLogger(name)
    log.addHandler(LoggingHandler(logger_provider=logs))
    log.setLevel(logging.INFO)

    reader = PeriodicExportingMetricReader(AzureMonitorMetricExporter(**options), export_interval_millis=1000)
    meter = MeterProvider(metric_readers=[reader]).get_meter(name)
    counters = {}

    def count(metric):
        if metric not in counters:
            counters[metric] = meter.create_counter(metric)
        counters[metric].add(1)

    return log, count
