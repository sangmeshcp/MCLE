# verifies(L1): oci/dataflow: CreateApplication, GetApplication, DeleteApplication
resource "oci_dataflow_application" "test" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  display_name   = "mcle-job"
  driver_shape   = "VM.Standard.E4.Flex"
  executor_shape = "VM.Standard.E4.Flex"
  language       = "PYTHON"
  num_executors  = 1
  spark_version  = "3.5.0"
  file_uri       = "oci://jobs@n/job.py"
  driver_shape_config {
    ocpus         = 1
    memory_in_gbs = 16
  }
  executor_shape_config {
    ocpus         = 1
    memory_in_gbs = 16
  }
}
